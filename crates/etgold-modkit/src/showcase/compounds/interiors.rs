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

use std::collections::{BTreeMap, BTreeSet};

use etgold_bsp::EgwInstance;
use glam::{Vec2, Vec3};

use super::super::props::PropKind;
use super::super::stock::{self, StockModel};
use super::super::terrain::{Household, Plot, Terrain};
use super::decor::{Decor, Mount};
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

/// A gap in a room's perimeter wall: points `a..b` (10 u outside the inner rect).
#[derive(Debug, Clone, Copy)]
struct Opening {
    a: Vec2,
    b: Vec2,
    /// Unit normal pointing into the room.
    inward: Vec2,
    /// A window bay (wall below a sill) rather than a doorway.
    window: bool,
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
    /// Points just outside the inner rect where the wall is open at floor level (doorways).
    doors: Vec<Vec2>,
    /// Open points of window bays (wall below a sill): kept clear in front, not 64 u around.
    windows: Vec<Vec2>,
    /// Contiguous runs of `doors` along the perimeter (doorways and window bays).
    openings: Vec<Opening>,
    /// Overhead slabs (upper floors, decks, attic ceilings): XY rect and underside height.
    ceilings: Vec<(Rect, f32)>,
    /// Every non-stair hull: XY rect and `z0..z1` (to check a wall is solid behind dressing).
    hulls: Vec<(Rect, f32, f32)>,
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

/// Something placed inside a building (model space).
#[derive(Debug, Clone, Copy)]
enum Fit {
    Gen(Gen),
    Stock(StockModel),
    Prop(PropKind),
    Decor(Decor),
}

impl Fit {
    fn half(self) -> Vec2 {
        match self {
            Self::Gen(g) => g.half(),
            Self::Prop(k) => k.half_footprint(),
            Self::Decor(d) => d.half(),
            Self::Stock(m) => {
                let (lo, hi) = m.bounds;
                Vec2::new(lo[0].abs().max(hi[0].abs()), lo[1].abs().max(hi[1].abs()))
            }
        }
    }

    fn height(self) -> f32 {
        match self {
            Self::Gen(g) => g.height(),
            Self::Decor(d) => d.height(),
            Self::Stock(m) => m.bounds.1[2] - m.bounds.0[2],
            // Crates, drums, haystacks, log piles: assume tall.
            Self::Prop(_) => 80.0,
        }
    }

    /// Short name for diagnostics.
    fn label(self) -> String {
        match self {
            Self::Gen(g) => g.stem().to_owned(),
            Self::Decor(d) => d.stem().to_owned(),
            Self::Prop(k) => k.stem().to_owned(),
            Self::Stock(m) => m.path.rsplit('/').next().unwrap_or(m.path).to_owned(),
        }
    }

    /// Bottom edge above the floor when hung on a wall.
    fn wall_bottom(self) -> f32 {
        match self {
            Self::Decor(d) => match d.mount() {
                Mount::Wall(z) => f32::from(z),
                _ => 48.0,
            },
            Self::Gen(Gen::NoticeBoard) => 44.0,
            Self::Gen(Gen::WallMap) => 50.0,
            Self::Gen(Gen::Picture) => 54.0,
            Self::Gen(Gen::WallShelf) => 62.0,
            Self::Gen(Gen::Crucifix | Gen::SignNoSmoking | Gen::SignAmmo | Gen::SignIssue) => 60.0,
            _ => 48.0,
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

/// What a building plot was used for once the front reached it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Story {
    /// Evacuated family home, left as it was.
    Home,
    /// Soldiers billeted in the house.
    Billet,
    /// Company command post.
    Hq,
    /// Forward aid post.
    AidPost,
}

impl Story {
    fn pick(plot: &Plot, rng: &mut SplitMix64) -> Self {
        if let Some(household) = plot.household {
            return match household {
                Household::Office => Self::Hq,
                Household::Billet => Self::Billet,
                Household::AidPost => Self::AidPost,
                _ => Self::Home,
            };
        }
        let r = rng.next_f32();
        match plot.kind {
            PropKind::House if r < 0.55 => Self::Billet,
            PropKind::Farmhouse => Self::Hq,
            PropKind::Cottage if r < 0.34 => Self::AidPost,
            _ => Self::Home,
        }
    }

    fn military(self) -> bool {
        matches!(self, Self::Billet | Self::Hq)
    }
}

struct RoomFiller<'a> {
    room: &'a Room,
    /// Already-furnished or keep-clear rects (barn drive lane, mill door lane, ...).
    taken: Vec<Rect>,
    /// Top height of each `taken` rect (keep-clear lanes are `0`: walls above them stay usable).
    taken_top: Vec<f32>,
    /// Keep-clear lanes (nothing hangs over them either).
    lanes: Vec<Rect>,
    /// Wall-hung and ceiling-hung dressing already placed.
    hung: Vec<Rect>,
    /// Decor props whose `.glb` exists.
    avail: &'a BTreeSet<Decor>,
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

/// Yaw that turns a model's front (local `-Y`) toward `inward`.
fn facing(inward: Vec2) -> f32 {
    inward.x.atan2(-inward.y).to_degrees()
}

impl<'a> RoomFiller<'a> {
    fn new(room: &'a Room, lanes: Vec<Rect>, avail: &'a BTreeSet<Decor>) -> Self {
        Self {
            room,
            taken_top: vec![0.0; lanes.len()],
            taken: lanes.clone(),
            lanes,
            hung: Vec::new(),
            avail,
            out: Vec::new(),
        }
    }

    /// `Fit` for decor `d` when its model exists.
    fn has(&self, d: Decor) -> Option<Fit> {
        self.avail.contains(&d).then_some(Fit::Decor(d))
    }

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
        // Window bays stay clear in front (furniture stands 16 u off the wall line there) and
        // a little to either side; doorways keep the full `door_clear`.
        let beside = Rect {
            lo: r.lo - Vec2::splat(door_clear.min(20.0)),
            hi: r.hi + Vec2::splat(door_clear.min(20.0)),
        };
        !room.doors.iter().any(|&d| grown.contains(d))
            && !room.windows.iter().any(|&w| beside.contains(w))
    }

    fn put(&mut self, fit: Fit, p: Vec2, yaw_deg: f32, r: Rect) {
        self.taken.push(r);
        self.taken_top.push(fit.height());
        self.out.push(Placed {
            fit,
            p,
            z: self.room.z,
            yaw_deg,
        });
    }

    /// Wall faces `(start, along, length, inward normal)`: the room perimeter plus every side of
    /// the partition walls standing inside it.
    fn faces(&self) -> Vec<(Vec2, Vec2, f32, Vec2)> {
        let inner = self.room.inner;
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
        faces
    }

    /// Whether solid wall stands behind wall dressing at `p` over its whole height
    /// (`bottom..top` above the floor): no window, vent or opening anywhere behind it.
    fn wall_behind(
        &self,
        p: Vec2,
        half: Vec2,
        along: Vec2,
        inward: Vec2,
        bottom: f32,
        top: f32,
    ) -> bool {
        let (lo, hi) = (self.room.z + bottom + 1.0, self.room.z + top - 1.0);
        [-0.95f32, -0.5, 0.0, 0.5, 0.95].iter().all(|&f| {
            let q = p - inward * (half.y + 4.0) + along * (half.x * f);
            let mut spans: Vec<(f32, f32)> = self
                .room
                .hulls
                .iter()
                .filter(|(r, z0, z1)| r.contains(q) && *z1 > lo && *z0 < hi)
                .map(|&(_, z0, z1)| (z0, z1))
                .collect();
            spans.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut reach = lo;
            for (z0, z1) in spans {
                if z0 > reach + 0.5 {
                    break;
                }
                reach = reach.max(z1);
            }
            reach >= hi
        })
    }

    /// Whether a footprint at `p` (front toward `inward`) has a wall behind its whole back.
    fn backed(&self, p: Vec2, half: Vec2, along: Vec2, inward: Vec2, samples: &[f32]) -> bool {
        samples.iter().all(|&f| {
            let q = p - inward * (half.y + 12.0) + along * (half.x * f);
            !self.room.inner.contains(q) || self.room.walls.iter().any(|w| w.contains(q))
        })
    }

    /// Place `fit` with its back against a wall (scanning all four sides from `start`).
    fn against_wall(&mut self, fit: Fit, rng: &mut SplitMix64) -> Option<(Vec2, f32)> {
        let half = fit.half();
        let faces = self.faces();
        let first = (rng.next_u64() % faces.len() as u64) as usize;
        for k in 0..faces.len() {
            let (base, along, len, inward) = faces[(first + k) % faces.len()];
            let yaw = facing(inward);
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
                if self.backed(p, half, along, inward, &[-0.8, 0.0, 0.8]) && self.free(&r, 64.0) {
                    self.put(fit, p, yaw, r);
                    return Some((p, yaw));
                }
            }
        }
        None
    }

    /// Floor decor against a wall, when its model exists.
    fn floor(&mut self, d: Decor, rng: &mut SplitMix64) -> Option<(Vec2, f32)> {
        let fit = self.has(d)?;
        self.against_wall(fit, rng)
    }

    /// Room for wall-hung dressing spanning `bottom..top` above the floor at rect `r`.
    fn wall_free(&self, r: &Rect, bottom: f32, door_clear: f32) -> bool {
        let room = self.room;
        // Wall dressing sits 0.5 u off the wall face.
        let shrunk = Rect {
            lo: room.inner.lo + Vec2::splat(0.25),
            hi: room.inner.hi - Vec2::splat(0.25),
        };
        if r.lo.x < shrunk.lo.x
            || r.lo.y < shrunk.lo.y
            || r.hi.x > shrunk.hi.x
            || r.hi.y > shrunk.hi.y
        {
            return false;
        }
        // Built-in hulls (hearths, benches, lofts) and stairs keep their wall; furniture only
        // blocks the wall above it up to its own top.
        if room.blockers.iter().any(|b| b.overlaps(r, 2.0))
            || room.stairs.iter().any(|s| s.overlaps(r, 24.0))
            || self.hung.iter().any(|h| h.overlaps(r, 8.0))
            || self
                .taken
                .iter()
                .zip(&self.taken_top)
                .any(|(t, &t_top)| t_top + 4.0 > bottom && t.overlaps(r, 4.0))
        {
            return false;
        }
        let grown = Rect {
            lo: r.lo - Vec2::splat(door_clear),
            hi: r.hi + Vec2::splat(door_clear),
        };
        !room
            .doors
            .iter()
            .chain(&room.windows)
            .any(|&d| grown.contains(d))
    }

    /// Hang non-solid `fit` flat on a wall (bottom edge [`Fit::wall_bottom`] above the floor),
    /// clear of doorways, window bays, stairs and anything standing in front.
    fn on_wall(&mut self, fit: Fit, rng: &mut SplitMix64) -> bool {
        if let Fit::Gen(g) = fit {
            debug_assert!(
                g.is_decor(),
                "{}: wall dressing must be non-solid",
                g.stem()
            );
        }
        let half = fit.half();
        let bottom = fit.wall_bottom();
        let top = bottom + fit.height();
        if top > 140.0 {
            return false;
        }
        let faces = self.faces();
        let first = (rng.next_u64() % faces.len() as u64) as usize;
        for k in 0..faces.len() {
            let (base, along, len, inward) = faces[(first + k) % faces.len()];
            let yaw = facing(inward);
            let steps = ((len - 2.0 * half.x - 16.0) / 16.0).floor();
            if steps < 0.0 {
                continue;
            }
            let n = steps as i32 + 1;
            let off = (rng.next_u64() % n as u64) as i32;
            for j in 0..n {
                let t = 8.0 + half.x + ((j + off) % n) as f32 * 16.0;
                let p = base + along * t + inward * (half.y + 0.5);
                let r = aabb(p, half, yaw);
                if self.backed(p, half, along, inward, &[-1.0, -0.5, 0.0, 0.5, 1.0])
                    && self.wall_behind(p, half, along, inward, bottom, top)
                    && self.wall_free(&r, bottom, 14.0)
                {
                    self.hung.push(r);
                    self.out.push(Placed {
                        fit,
                        p,
                        z: self.room.z + bottom,
                        yaw_deg: yaw,
                    });
                    return true;
                }
            }
        }
        false
    }

    fn wall_items(&mut self, items: &[Fit], rng: &mut SplitMix64) {
        for &fit in items {
            let _ = self.against_wall(fit, rng);
        }
    }

    fn hang_items(&mut self, items: &[Fit], rng: &mut SplitMix64) {
        for &fit in items {
            let _ = self.on_wall(fit, rng);
        }
    }

    /// Hang `fit` on the wall right beside a window bay (curtains).
    fn beside_window(&mut self, fit: Fit, rng: &mut SplitMix64) -> bool {
        let windows: Vec<Opening> = self
            .room
            .openings
            .iter()
            .filter(|o| o.window)
            .copied()
            .collect();
        if windows.is_empty() {
            return false;
        }
        let half = fit.half();
        let bottom = fit.wall_bottom();
        let first = (rng.next_u64() % windows.len() as u64) as usize;
        for k in 0..windows.len() {
            let w = windows[(first + k) % windows.len()];
            let along = (w.b - w.a).try_normalize().unwrap_or(Vec2::X);
            for (edge, side) in [(w.a, -1.0f32), (w.b, 1.0)] {
                let p = edge + along * side * (8.0 + half.x) + w.inward * (10.0 + half.y + 0.5);
                let yaw = facing(w.inward);
                let r = aabb(p, half, yaw);
                if self.backed(p, half, along, w.inward, &[-1.0, 0.0, 1.0])
                    && self.wall_behind(p, half, along, w.inward, bottom, bottom + fit.height())
                    && self.wall_free(&r, bottom, 2.0)
                {
                    self.hung.push(r);
                    self.out.push(Placed {
                        fit,
                        p,
                        z: self.room.z + bottom,
                        yaw_deg: yaw,
                    });
                    return true;
                }
            }
        }
        false
    }

    /// Hang non-solid `fit` from the ceiling at `at` (or anywhere), its bottom at least 88 u
    /// above the floor and never over stairs or keep-clear lanes.
    fn hang(&mut self, fit: Fit, at: Option<Vec2>, rng: &mut SplitMix64) -> bool {
        let half = fit.half();
        let inner = self.room.inner;
        let cands: Vec<Vec2> = match at {
            Some(p) => vec![p],
            None => (0..16)
                .map(|_| {
                    Vec2::new(
                        rng.range(
                            inner.lo.x + 40.0,
                            (inner.hi.x - 40.0).max(inner.lo.x + 41.0),
                        ),
                        rng.range(
                            inner.lo.y + 40.0,
                            (inner.hi.y - 40.0).max(inner.lo.y + 41.0),
                        ),
                    )
                })
                .collect(),
        };
        for p in cands {
            let r = aabb(p, half, 0.0);
            if !inner.contains(p)
                || self.room.stairs.iter().any(|s| s.overlaps(&r, 24.0))
                || self.lanes.iter().any(|l| l.overlaps(&r, 8.0))
                || self.hung.iter().any(|h| h.overlaps(&r, 48.0))
            {
                continue;
            }
            let Some(ceiling) = self
                .room
                .ceilings
                .iter()
                .filter(|(c, _)| c.contains(p))
                .map(|&(_, z)| z)
                .reduce(f32::min)
            else {
                continue;
            };
            if ceiling - fit.height() < self.room.z + 88.0 {
                continue;
            }
            self.hung.push(r);
            self.out.push(Placed {
                fit,
                p,
                z: ceiling,
                yaw_deg: rng.range(0.0, 360.0),
            });
            return true;
        }
        false
    }

    /// Small iron stove against a wall with its flue pipe stacked up to the ceiling (no pipe
    /// where the room has no ceiling slab above the stove).
    fn stove(&mut self, rng: &mut SplitMix64) {
        let Some((p, yaw)) = self.floor(Decor::IronStoveSmall, rng) else {
            return;
        };
        let Some(pipe) = self.has(Decor::StoveFluePipe) else {
            return;
        };
        // Socket at (0, +4.7, 36) in stove space.
        let q = p + rot(Vec2::new(0.0, 4.7), yaw);
        let Some(ceiling) = self
            .room
            .ceilings
            .iter()
            .filter(|(c, _)| c.contains(q))
            .map(|&(_, z)| z - self.room.z)
            .reduce(f32::min)
        else {
            return;
        };
        let mut z = 36.0;
        while z < ceiling && z < 260.0 {
            self.on_top(pipe, q, z, yaw);
            z += 32.0;
        }
    }

    /// Non-solid `fit` resting on top of something at height `z_top` above the floor.
    fn on_top(&mut self, fit: Fit, p: Vec2, z_top: f32, yaw_deg: f32) {
        self.out.push(Placed {
            fit,
            p,
            z: self.room.z + z_top,
            yaw_deg,
        });
    }

    /// Non-solid floor scatter just inside a window bay (debris, casings, a sniper's bedroll).
    fn under_window(&mut self, fit: Fit, rng: &mut SplitMix64) -> bool {
        let windows: Vec<Opening> = self
            .room
            .openings
            .iter()
            .filter(|o| o.window)
            .copied()
            .collect();
        if windows.is_empty() {
            return false;
        }
        let half = fit.half();
        let first = (rng.next_u64() % windows.len() as u64) as usize;
        for k in 0..windows.len() {
            let w = windows[(first + k) % windows.len()];
            let p = (w.a + w.b) * 0.5 + w.inward * (14.0 + half.y);
            let yaw = facing(w.inward) + rng.range(-10.0, 10.0);
            let r = aabb(p, half, facing(w.inward));
            if !self.room.inner.contains(r.lo)
                || !self.room.inner.contains(r.hi)
                || self.room.stairs.iter().any(|s| s.overlaps(&r, 8.0))
                || self.room.blockers.iter().any(|b| b.overlaps(&r, 0.0))
            {
                continue;
            }
            self.on_top(fit, p, 0.2, yaw);
            return true;
        }
        false
    }

    /// Flat non-solid rug centred at `p` (under the table, or mid-room).
    fn rug(&mut self, p: Vec2, yaw_deg: f32) {
        let r = aabb(p, Gen::Rug.half(), yaw_deg);
        let inner = self.room.inner;
        if r.lo.x < inner.lo.x + 8.0
            || r.lo.y < inner.lo.y + 8.0
            || r.hi.x > inner.hi.x - 8.0
            || r.hi.y > inner.hi.y - 8.0
            || self.room.stairs.iter().any(|s| s.overlaps(&r, 8.0))
            || self.room.blockers.iter().any(|b| b.overlaps(&r, 0.0))
        {
            return;
        }
        self.on_top(Fit::Gen(Gen::Rug), p, 0.1, yaw_deg);
    }

    /// Free-standing `fit` near the room centre (`yaw` multiple of 90).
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

    /// Dining table with chairs on its long sides; returns the table position and yaw.
    fn table_set(&mut self, rng: &mut SplitMix64) -> Option<(Vec2, f32)> {
        let yaw = if self.room.inner.size().x >= self.room.inner.size().y {
            0.0
        } else {
            90.0
        };
        let table = Gen::Table.half();
        let p = self.centred(Fit::Gen(Gen::Table), yaw)?;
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
        Some((p, yaw))
    }

    /// Table set dressed for `story`: rug under it, a meal or field kit on top, lamp above.
    fn dining(&mut self, story: Story, rng: &mut SplitMix64) {
        let Some((p, yaw)) = self.table_set(rng) else {
            return;
        };
        self.rug(p, yaw);
        let set = match story {
            Story::Home => self.has(Decor::TablewareSet),
            Story::Billet | Story::Hq => self.has(Decor::MilitaryTabletopSet),
            Story::AidPost => None,
        };
        match set {
            Some(fit) => self.on_top(fit, p, 30.0, yaw),
            None => {
                let top = if story == Story::AidPost || rng.next_f32() < 0.5 {
                    stock::BOOKS
                } else {
                    stock::DESK_LAMP
                };
                let u = rot(Vec2::X, yaw);
                self.on_top(
                    Fit::Stock(top),
                    p + u * rng.range(-14.0, 14.0),
                    30.0,
                    rng.range(0.0, 360.0),
                );
            }
        }
        if let Some(lamp) = self.has(Decor::OilLampHanging) {
            let _ = self.hang(lamp, Some(p), rng);
        }
    }

    /// Church nave: altar at the end away from the doors, pews in rows facing it. Returns the
    /// pews placed `(centre, yaw)`.
    fn nave(&mut self) -> Vec<(Vec2, f32)> {
        let mut pews = Vec::new();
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
        let altar_yaw = facing(-dir);
        let r = aabb(altar_p, Gen::Altar.half(), altar_yaw);
        if self.free(&r, 24.0) {
            self.put(Fit::Gen(Gen::Altar), altar_p, altar_yaw, r);
        }
        // Pews face the altar: their front (-Y) points along `dir`.
        let pew_yaw = facing(dir);
        let pew = Gen::Pew.half();
        let lateral = (half_w - 36.0 - pew.x).min(pew.x + 40.0);
        if lateral < pew.x + 20.0 {
            return pews;
        }
        let mut d = half_len - 150.0;
        while d > -half_len + 110.0 {
            for side in [-1.0f32, 1.0] {
                let p = c + dir * d + across * side * lateral;
                let r = aabb(p, pew, pew_yaw);
                if self.free(&r, 48.0) {
                    self.taken.push(r);
                    self.taken_top.push(Gen::Pew.height());
                    self.out.push(Placed {
                        fit: Fit::Gen(Gen::Pew),
                        p,
                        z: self.room.z,
                        yaw_deg: pew_yaw,
                    });
                    pews.push((p, pew_yaw));
                }
            }
            d -= 64.0;
        }
        pews
    }
}

/// Furnish one room according to the plot and its occupants. `sniper` turns this
/// room into a sniper's nest (one upper room of a billeted house).
fn furnish_room(
    plot: &Plot,
    room: &Room,
    story: Story,
    sniper: bool,
    avail: &BTreeSet<Decor>,
    rng: &mut SplitMix64,
) -> Vec<Placed> {
    let kind = plot.kind;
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
        // Motor-pool bays stay clear forward of the rear bench line (vehicles, spawns).
        PropKind::HqGarage => vec![Rect {
            lo: Vec2::new(-300.0, -200.0),
            hi: Vec2::new(300.0, 100.0),
        }],
        _ => Vec::new(),
    };
    let mut f = RoomFiller::new(room, lanes, avail);
    use Fit::{Gen as G, Prop as P, Stock as S};
    let helmet = if rng.next_f32() < 0.5 {
        Decor::HelmetAxis
    } else {
        Decor::HelmetAllied
    };
    // Reserve the defining objects before the generic furniture takes wall space.
    // The same clearance and optional-asset rules apply to every trade.
    if !room.upper {
        match plot.household {
            Some(Household::Baker) => {
                f.stove(rng);
                for d in [Decor::PlatformScale, Decor::SackPallet, Decor::SackTruck] {
                    let _ = f.floor(d, rng);
                }
                f.wall_items(&[G(Gen::Workbench)], rng);
            }
            Some(Household::Dairy) => {
                for d in [Decor::ButterChurn, Decor::MilkChurn, Decor::MilkChurn] {
                    let _ = f.floor(d, rng);
                }
            }
            Some(Household::Tailor | Household::Weaver) => {
                let machine = if plot.household == Some(Household::Tailor) {
                    Decor::SewingMachineTreadle
                } else {
                    Decor::SpinningWheel
                };
                let _ = f.floor(machine, rng);
                if let Some((p, yaw)) = f.against_wall(G(Gen::Desk), rng) {
                    if let Some(lamp) = f.has(Decor::OilLampTable) {
                        f.on_top(lamp, p + rot(Vec2::new(17.0, 2.0), yaw), 31.0, yaw);
                    }
                    f.on_top(
                        S(stock::BOOKS),
                        p + rot(Vec2::new(-8.0, 0.0), yaw),
                        31.0,
                        yaw,
                    );
                }
            }
            Some(Household::Evacuees) => {
                let _ = f.floor(Decor::SuitcaseClosed, rng);
                let _ = f.under_window(G(Gen::PlasterScatter), rng);
            }
            Some(Household::Billet) => {
                let _ = f.floor(Decor::FoldBunk, rng);
            }
            _ => {}
        }
    }
    match kind {
        PropKind::Church => {
            let pews = f.nave();
            f.wall_items(&[S(stock::VASE), G(Gen::Bench)], rng);
            let _ = f.floor(Decor::VotiveCandleStand, rng);
            // Aid station: stretchers laid across the pew seats.
            if let Some(stretcher) = f.has(Decor::StretcherFloor) {
                for &(p, yaw) in pews.iter().skip(1).step_by(3).take(3) {
                    f.on_top(stretcher, p, 19.0, yaw + 90.0);
                }
            }
            let _ = f.floor(Decor::StretcherLeaning, rng);
            f.hang_items(
                &[
                    G(Gen::Crucifix),
                    G(Gen::Picture),
                    G(Gen::Picture),
                    G(Gen::Picture),
                    G(Gen::NoticeBoard),
                ],
                rng,
            );
            for _ in 0..2 {
                let _ = f.under_window(G(Gen::PlasterScatter), rng);
            }
        }
        PropKind::House | PropKind::Farmhouse | PropKind::Cottage if room.upper => {
            let bed = f.against_wall(G(Gen::Bed), rng);
            f.wall_items(&[G(Gen::Wardrobe), G(Gen::Bed), G(Gen::Dresser)], rng);
            let _ = f.against_wall(S(stock::CHAIR_HIBACK), rng);
            // Half-packed suitcase on the bed: the evacuation.
            if matches!(plot.household, None | Some(Household::Evacuees))
                && let (Some((p, yaw)), Some(case)) = (bed, f.has(Decor::SuitcaseOpen))
            {
                f.on_top(case, p + rot(Vec2::new(4.0, -16.0), yaw), 22.0, yaw + 8.0);
            }
            let _ = f.floor(Decor::Washstand, rng);
            if kind == PropKind::Farmhouse {
                let _ = f.floor(Decor::SewingMachineTreadle, rng);
                let _ = f.floor(Decor::Crib, rng);
            }
            if matches!(plot.household, None | Some(Household::Evacuees)) {
                let _ = f.floor(Decor::SuitcaseClosed, rng);
            }
            let rail = if story.military() {
                let _ = f.floor(helmet, rng);
                Decor::CoatPegRailMilitary
            } else {
                Decor::CoatPegRailCivilian
            };
            if let Some(rail) = f.has(rail) {
                let _ = f.on_wall(rail, rng);
            }
            f.hang_items(&[G(Gen::Picture), G(Gen::Crucifix)], rng);
            if let Some(curtain) = f.has(Decor::BlackoutCurtain) {
                let _ = f.beside_window(curtain, rng);
            }
            let c = (room.inner.lo + room.inner.hi) * 0.5;
            f.rug(
                c,
                if room.inner.size().x >= room.inner.size().y {
                    0.0
                } else {
                    90.0
                },
            );
            if sniper {
                let _ = f.under_window(G(Gen::Bedroll), rng);
                let _ = f.under_window(G(Gen::PlasterScatter), rng);
                let _ = f.floor(Decor::AmmoBoxMg, rng);
                let _ = f.floor(helmet, rng);
            }
        }
        PropKind::Cottage => {
            f.dining(story, rng);
            if story == Story::AidPost {
                let _ = f.floor(Decor::StretcherLeaning, rng);
                let _ = f.floor(Decor::StretcherLeaning, rng);
                let _ = f.floor(Decor::StretcherFloor, rng);
                let _ = f.under_window(G(Gen::PlasterScatter), rng);
            } else if plot.household.is_none() {
                let _ = f.floor(Decor::ButterChurn, rng);
                let _ = f.floor(Decor::SpinningWheel, rng);
                let _ = f.floor(Decor::MilkChurn, rng);
            }
            f.wall_items(
                &[
                    G(Gen::Stove),
                    G(Gen::Bed),
                    G(Gen::Dresser),
                    S(stock::BARREL),
                ],
                rng,
            );
            f.hang_items(&[G(Gen::Crucifix), G(Gen::Picture), G(Gen::WallShelf)], rng);
            for d in [Decor::WallClock, Decor::CoatPegRailCivilian] {
                if let Some(fit) = f.has(d) {
                    let _ = f.on_wall(fit, rng);
                }
            }
            if let Some(curtain) = f.has(Decor::BlackoutCurtain) {
                let _ = f.beside_window(curtain, rng);
            }
        }
        PropKind::House | PropKind::Farmhouse => {
            f.dining(story, rng);
            let _ = f.floor(Decor::Armchair, rng);
            if kind == PropKind::Farmhouse && plot.household.is_none() {
                let _ = f.floor(Decor::MilkChurn, rng);
                let _ = f.floor(Decor::MilkChurn, rng);
            }
            match story {
                Story::Hq => {
                    if let Some((p, yaw)) = f.against_wall(G(Gen::Desk), rng) {
                        let lamp = f.has(Decor::OilLampTable).unwrap_or(S(stock::DESK_LAMP));
                        f.on_top(lamp, p + rot(Vec2::new(-16.0, 4.0), yaw), 31.0, yaw);
                        f.on_top(
                            S(stock::BOOKS),
                            p + rot(Vec2::new(8.0, 0.0), yaw),
                            31.0,
                            yaw,
                        );
                    }
                    let _ = f.against_wall(G(Gen::FilingCabinet), rng);
                    let _ = f.floor(Decor::TelephoneSwitchboard, rng);
                    let _ = f.floor(Decor::CableReelSmall, rng);
                    f.hang_items(
                        &[G(Gen::WallMap), G(Gen::WallMap), G(Gen::NoticeBoard)],
                        rng,
                    );
                }
                Story::Billet => {
                    let _ = f.floor(Decor::JerryCan, rng);
                    let _ = f.floor(Decor::AmmoBoxMg, rng);
                    let _ = f.floor(helmet, rng);
                    f.hang_items(&[G(Gen::WallMap)], rng);
                }
                Story::Home | Story::AidPost => {
                    if plot.household.is_none() {
                        let _ = f.floor(Decor::SuitcaseClosed, rng);
                    }
                    f.hang_items(&[G(Gen::WallShelf)], rng);
                }
            }
            if plot.household != Some(Household::Baker) {
                f.wall_items(&[G(Gen::Stove)], rng);
            }
            f.wall_items(
                &[
                    G(Gen::Bookshelf),
                    G(Gen::Dresser),
                    G(Gen::Bench),
                    S(stock::VASE),
                    S(stock::BARREL),
                ],
                rng,
            );
            let military = [Decor::RifleRackWall, Decor::CoatPegRailMilitary];
            let civilian = [Decor::CoatPegRailCivilian, Decor::WallClock];
            let rails = if story.military() { military } else { civilian };
            for d in rails {
                if let Some(fit) = f.has(d) {
                    let _ = f.on_wall(fit, rng);
                }
            }
            if story.military()
                && let Some(clock) = f.has(Decor::WallClock)
            {
                let _ = f.on_wall(clock, rng);
            }
            f.hang_items(&[G(Gen::Picture), G(Gen::Picture), G(Gen::Crucifix)], rng);
            if let Some(curtain) = f.has(Decor::BlackoutCurtain) {
                let _ = f.beside_window(curtain, rng);
                let _ = f.beside_window(curtain, rng);
            }
        }
        PropKind::Barn => {
            for d in [
                Decor::TarpMotorcycle,
                Decor::ShellCrateStack,
                Decor::SackPallet,
                Decor::MilkChurn,
                Decor::MilkChurn,
                Decor::JerryCan,
                Decor::JerryCan,
            ] {
                let _ = f.floor(d, rng);
            }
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
            f.hang_items(&[G(Gen::WallShelf)], rng);
            if let Some(rail) = f.has(Decor::CoatPegRailCivilian) {
                let _ = f.on_wall(rail, rng);
            }
            if let Some(lamp) = f.has(Decor::OilLampHanging) {
                let _ = f.hang(lamp, None, rng);
            }
        }
        PropKind::Warehouse => {
            for d in [
                Decor::SackPallet,
                Decor::ShellCrateStack,
                Decor::SackPallet,
                Decor::TankSpareParts,
                Decor::PlatformScale,
                Decor::SackTruck,
                Decor::JerryCan,
                Decor::JerryCan,
            ] {
                let _ = f.floor(d, rng);
            }
            f.stove(rng);
            if let Some((p, yaw)) = f.against_wall(G(Gen::Desk), rng) {
                f.on_top(
                    S(stock::BOOKS),
                    p + rot(Vec2::new(6.0, 0.0), yaw),
                    31.0,
                    yaw,
                );
            }
            let _ = f.against_wall(G(Gen::FilingCabinet), rng);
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
            f.hang_items(
                &[
                    G(Gen::SignNoSmoking),
                    G(Gen::SignAmmo),
                    G(Gen::SignIssue),
                    G(Gen::NoticeBoard),
                    G(Gen::WallMap),
                    G(Gen::SignNoSmoking),
                ],
                rng,
            );
            for d in [Decor::ChainHoist, Decor::ChainHoist, Decor::OilLampHanging] {
                if let Some(fit) = f.has(d) {
                    let _ = f.hang(fit, None, rng);
                }
            }
        }
        PropKind::Watermill if !room.upper => {
            for d in [Decor::PlatformScale, Decor::SackPallet] {
                let _ = f.floor(d, rng);
            }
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
            f.hang_items(&[G(Gen::NoticeBoard), G(Gen::WallShelf)], rng);
            for d in [Decor::ChainHoist, Decor::OilLampHanging] {
                if let Some(fit) = f.has(d) {
                    let _ = f.hang(fit, None, rng);
                }
            }
        }
        PropKind::Watermill => {
            // Stone floor over the crossing: engineers have wired the bridge for demolition.
            if let Some((p, yaw)) = f.floor(Decor::ExplosiveCrateStack, rng)
                && let Some(det) = f.has(Decor::DetonatorBox)
            {
                f.on_top(det, p + rot(Vec2::new(-8.0, 0.0), yaw), 30.5, yaw - 15.0);
            }
            for d in [Decor::CableReelSmall, Decor::SpareMillstone] {
                let _ = f.floor(d, rng);
            }
            f.wall_items(&[G(Gen::Rack), P(PropKind::SupplyCrate), G(Gen::Bed)], rng);
            let _ = f.floor(Decor::AmmoBoxMg, rng);
            f.hang_items(&[G(Gen::WallMap)], rng);
            // Observation post over the crossing.
            let _ = f.under_window(G(Gen::Bedroll), rng);
            let _ = f.under_window(G(Gen::PlasterScatter), rng);
        }
        PropKind::Bunker => {
            for d in [
                Decor::FoldBunk,
                Decor::AmmoBoxMg,
                Decor::AmmoBoxMg,
                Decor::HelmetAxis,
            ] {
                let _ = f.floor(d, rng);
            }
            f.stove(rng);
            f.wall_items(
                &[G(Gen::Bench), P(PropKind::SupplyCrate), G(Gen::Table)],
                rng,
            );
            f.hang_items(&[G(Gen::WallMap), G(Gen::SignAmmo)], rng);
        }
        PropKind::HqGarage => {
            for d in [Decor::EngineStand, Decor::JerryCan, Decor::JerryCan] {
                let _ = f.floor(d, rng);
            }
            f.wall_items(&[G(Gen::Workbench), G(Gen::Rack)], rng);
            f.hang_items(&[G(Gen::SignNoSmoking), G(Gen::NoticeBoard)], rng);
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
            if g.is_decor() {
                assert!(hulls.is_empty(), "{}: decor stays non-solid", g.stem());
                continue;
            }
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

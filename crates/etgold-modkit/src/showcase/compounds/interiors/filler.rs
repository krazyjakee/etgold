//! Clearance-checked interior placement engine ([`RoomFiller`]), placed prop descriptors,
//! and building occupation [`Story`] selection.

use std::collections::BTreeSet;

use glam::Vec2;

use super::super::super::props::PropKind;
use super::super::super::stock::{self, StockModel};
use super::super::super::terrain::{Household, Plot};
use super::super::decor::{Decor, Mount};
use super::super::furniture::Gen;
use super::hull_analyze::{Opening, Rect, Room};
use crate::noise::SplitMix64;

/// Something placed inside a building (model space).
#[derive(Debug, Clone, Copy)]
pub(super) enum Fit {
    Gen(Gen),
    Stock(StockModel),
    Prop(PropKind),
    Decor(Decor),
}

impl Fit {
    pub(super) fn half(self) -> Vec2 {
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

    pub(super) fn height(self) -> f32 {
        match self {
            Self::Gen(g) => g.height(),
            Self::Decor(d) => d.height(),
            Self::Stock(m) => m.bounds.1[2] - m.bounds.0[2],
            // Crates, drums, haystacks, log piles: assume tall.
            Self::Prop(_) => 80.0,
        }
    }

    /// Short name for diagnostics.
    pub(super) fn label(self) -> String {
        match self {
            Self::Gen(g) => g.stem().to_owned(),
            Self::Decor(d) => d.stem().to_owned(),
            Self::Prop(k) => k.stem().to_owned(),
            Self::Stock(m) => m.path.rsplit('/').next().unwrap_or(m.path).to_owned(),
        }
    }

    /// Bottom edge above the floor when hung on a wall.
    pub(super) fn wall_bottom(self) -> f32 {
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
pub(super) struct Placed {
    pub(super) fit: Fit,
    pub(super) p: Vec2,
    pub(super) z: f32,
    pub(super) yaw_deg: f32,
}

/// What a building plot was used for once the front reached it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Story {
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
    pub(super) fn pick(plot: &Plot, rng: &mut SplitMix64) -> Self {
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

    pub(super) fn military(self) -> bool {
        matches!(self, Self::Billet | Self::Hq)
    }
}

pub(super) struct RoomFiller<'a> {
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
    pub(super) out: Vec<Placed>,
}

pub(super) fn rot(v: Vec2, yaw_deg: f32) -> Vec2 {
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
    pub(super) fn new(room: &'a Room, lanes: Vec<Rect>, avail: &'a BTreeSet<Decor>) -> Self {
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
    pub(super) fn has(&self, d: Decor) -> Option<Fit> {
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
    pub(super) fn against_wall(&mut self, fit: Fit, rng: &mut SplitMix64) -> Option<(Vec2, f32)> {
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
    pub(super) fn floor(&mut self, d: Decor, rng: &mut SplitMix64) -> Option<(Vec2, f32)> {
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
    pub(super) fn on_wall(&mut self, fit: Fit, rng: &mut SplitMix64) -> bool {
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

    pub(super) fn wall_items(&mut self, items: &[Fit], rng: &mut SplitMix64) {
        for &fit in items {
            let _ = self.against_wall(fit, rng);
        }
    }

    pub(super) fn hang_items(&mut self, items: &[Fit], rng: &mut SplitMix64) {
        for &fit in items {
            let _ = self.on_wall(fit, rng);
        }
    }

    /// Hang `fit` on the wall right beside a window bay (curtains).
    pub(super) fn beside_window(&mut self, fit: Fit, rng: &mut SplitMix64) -> bool {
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
    pub(super) fn hang(&mut self, fit: Fit, at: Option<Vec2>, rng: &mut SplitMix64) -> bool {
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
    pub(super) fn stove(&mut self, rng: &mut SplitMix64) {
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
    pub(super) fn on_top(&mut self, fit: Fit, p: Vec2, z_top: f32, yaw_deg: f32) {
        self.out.push(Placed {
            fit,
            p,
            z: self.room.z + z_top,
            yaw_deg,
        });
    }

    /// Non-solid floor scatter just inside a window bay (debris, casings, a sniper's bedroll).
    pub(super) fn under_window(&mut self, fit: Fit, rng: &mut SplitMix64) -> bool {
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
    pub(super) fn rug(&mut self, p: Vec2, yaw_deg: f32) {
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
    pub(super) fn dining(&mut self, story: Story, rng: &mut SplitMix64) {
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
    pub(super) fn nave(&mut self) -> Vec<(Vec2, f32)> {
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

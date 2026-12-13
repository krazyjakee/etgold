//! Street-side additions follow the final plot yaw and foundation height.
//! Distances are measured outwards from the masonry, not from the eaves.

use glam::Vec3;

use super::super::push_obb_brush;
use super::super::terrain::{Household, Plot};

const OAK: &str = "textures/town_wood/wood_c01";
const BOARD: &str = "textures/town_wood/wood_c08";
const IRON: &str = "textures/metal_misc/ametal_m01";
const CANVAS: &str = "textures/egypt_props_sd/siwa_canvas1";
const TILE: &str = "textures/miltary_wall/mroof_m01a";

struct Front<'a> {
    plot: &'a Plot,
    out: &'a mut String,
}

impl Front<'_> {
    fn part(&mut self, lo: [f32; 3], hi: [f32; 3], texture: &str) {
        let (lo, hi) = (Vec3::from_array(lo), Vec3::from_array(hi));
        let mid = (lo + hi) * 0.5;
        let obb = self.plot.obb();
        let depth = obb.half.y - 24.0 + mid.y;
        let center = obb.c + obb.u * mid.x - obb.u.perp() * depth;
        push_obb_brush(
            self.out,
            center.extend(self.plot.z + mid.z),
            (hi - lo) * 0.5,
            self.plot.yaw_deg.to_radians(),
            (texture, texture),
        );
    }

    // Brackets flank the lintel. The lowest piece clears the 112 u doorway.
    fn hood(&mut self, x: f32, depth: f32, roof: &str) {
        for post in [x - 59.0, x + 51.0] {
            self.part([post, 0.0, 118.0], [post + 8.0, depth - 4.0, 128.0], OAK);
        }
        self.part([x - 70.0, 0.0, 128.0], [x + 70.0, depth, 135.0], roof);
        self.part(
            [x - 70.0, depth, 124.0],
            [x + 70.0, depth + 4.0, 135.0],
            BOARD,
        );
    }

    // Open shutters lie beside the reveal, leaving the full 64 u window bay.
    fn shutter(&mut self, x: f32, z: f32, boards: &str) {
        self.part([x, 0.0, z], [x + 28.0, 7.0, z + 68.0], boards);
        for h in [z + 9.0, z + 53.0] {
            self.part([x + 2.0, 7.0, h], [x + 26.0, 10.0, h + 5.0], IRON);
        }
    }
}

pub(super) fn emit(plot: &Plot, out: &mut String) {
    let Some(occupant) = plot.household else {
        return;
    };
    let mut f = Front { plot, out };
    match occupant {
        Household::Baker => {
            // Wide shop awning over the left window, with a short valance.
            for x in [-211.0, -66.0] {
                f.part([x, 0.0, 126.0], [x + 8.0, 60.0, 134.0], OAK);
            }
            f.part([-218.0, 0.0, 134.0], [-51.0, 64.0, 140.0], CANVAS);
            f.part([-218.0, 60.0, 117.0], [-51.0, 64.0, 134.0], CANVAS);
            f.shutter(61.0, 48.0, BOARD);
            f.shutter(171.0, 48.0, BOARD);
        }
        Household::Evacuees => {
            // A lost shutter and two newer planks covering a split in the render.
            f.shutter(-199.0, 48.0, OAK);
            for x in [60.0, 76.0] {
                f.part([x, 0.0, 22.0], [x + 14.0, 6.0, 111.0], BOARD);
            }
        }
        Household::Billet => {
            f.hood(0.0, 44.0, TILE);
            f.shutter(-89.0, 204.0, OAK);
            f.shutter(61.0, 204.0, OAK);
        }
        Household::Dairy => {
            f.hood(180.0, 62.0, BOARD);
            f.shutter(-249.0, 48.0, OAK);
            f.shutter(-139.0, 48.0, BOARD);
        }
        Household::Office => {
            f.hood(-60.0, 48.0, TILE);
            f.shutter(101.0, 204.0, OAK);
            f.shutter(221.0, 204.0, OAK);
        }
        // Cottages already have shutters and low eaves. Vary the entrance
        // below the existing overhang without touching the side entrance.
        Household::Tailor => {
            f.part([-45.0, 0.0, 92.0], [-38.0, 38.0, 98.0], IRON);
            f.part([-44.0, 12.0, 56.0], [-39.0, 36.0, 92.0], CANVAS);
        }
        Household::AidPost => {
            f.part([-159.0, 0.0, 121.0], [-33.0, 58.0, 126.0], CANVAS);
            for x in [-154.0, -44.0] {
                f.part([x, 0.0, 112.0], [x + 7.0, 54.0, 121.0], OAK);
            }
        }
        Household::Weaver => {
            for h in [36.0, 51.0, 66.0] {
                f.part([-184.0, 0.0, h], [-148.0, 5.0, h + 13.0], BOARD);
            }
        }
    }
}

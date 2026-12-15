//! Independent historical route fixtures for parity checks.
pub(super) const STATION_MS: i32 = 15000;
pub(super) const TRANSMISSION_MS: i32 = 90000;
pub(super) const COUNTDOWN_MS: i32 = 35000;
pub(super) const TRAIN_SPEED: f32 = 90.;
pub(super) const REVERSE_SPEED: f32 = 45.;
pub(super) const HUT: glam::Vec3 = glam::Vec3::new(2048., 6656., 584.);
pub(super) const HALL: glam::Vec3 = glam::Vec3::new(21632., -9920., 1868.);
use glam::Vec3;

const RADIUS: f32 = 4608.;
const SIN_60: f32 = 0.866_025_4;
const ARC: f32 = RADIUS * std::f32::consts::FRAC_PI_3;
const FIRST: f32 = 5120.;
const LEDGE: f32 = FIRST + ARC;
const LEDGE_X: f32 = 15360. - RADIUS * SIN_60;
const SECOND: f32 = LEDGE + 4864. / SIN_60;
const STRAIGHT: f32 = SECOND + ARC;
const STRAIGHT_X: f32 = LEDGE_X - (SECOND - LEDGE) * 0.5 - RADIUS * SIN_60;

pub(super) const PIVOTS: [f32; 4] = [384., 1024., 1536., 2048.];
pub(super) const SIDING: f32 = LEDGE + (7168. - 3456.) / SIN_60;
pub(super) const BRIDGE: f32 = STRAIGHT + STRAIGHT_X - 2880.;
pub(super) const FINISH: f32 = STRAIGHT + STRAIGHT_X + 7680.;

pub(super) fn pose(s: f32) -> (Vec3, f32) {
    let (x, y, yaw) = if s <= FIRST {
        (20480. - s, -9472., 0.)
    } else if s <= LEDGE {
        let t = (s - FIRST) / RADIUS;
        (
            15360. - RADIUS * t.sin(),
            -4864. - RADIUS * t.cos(),
            -t.to_degrees(),
        )
    } else if s <= SECOND {
        let d = s - LEDGE;
        (LEDGE_X - d * 0.5, -7168. + d * SIN_60, -60.)
    } else if s <= STRAIGHT {
        let t = (STRAIGHT - s) / RADIUS;
        (
            STRAIGHT_X + RADIUS * t.sin(),
            RADIUS * (t.cos() - 1.),
            -t.to_degrees(),
        )
    } else {
        (STRAIGHT_X - (s - STRAIGHT), 0., 0.)
    };
    (Vec3::new(x, y, 1792.), yaw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn railway_is_continuous_at_every_join() {
        for s in [FIRST, LEDGE, SECOND, STRAIGHT] {
            let (a, yaw) = pose(s - 0.5);
            let (b, next) = pose(s + 0.5);
            assert!((a.distance(b) - 1.).abs() < 0.01);
            assert!((next - yaw).abs() < 0.01);
        }
        assert!(pose(FINISH).0.distance(Vec3::new(-7680., 0., 1792.)) < 0.01);
    }
}

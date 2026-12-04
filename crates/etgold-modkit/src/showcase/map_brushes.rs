use std::fmt::Write as _;

use glam::{Vec2, Vec3};

use super::stock;
use super::terrain::{
    FLOODPLAIN_Z, Obb, RIVER_BED_Z, RIVER_END_Y, RIVER_WATER_END_Y, RIVER_WATER_Z, Terrain, river_x,
};

pub(super) const BRIDGE_DECK: (&str, &str) = (
    "textures/assault_rock/concrete_m02",
    "textures/castle_wall/castle_c17",
);
pub(super) const BRIDGE_STONE: (&str, &str) = (
    "textures/castle_wall/castle_c17",
    "textures/castle_wall/castle_c17",
);
pub(super) const FIELD_WALL: (&str, &str) = (
    "textures/town_wall/town_c38a",
    "textures/town_wall/town_c38a",
);
pub(super) const REVETMENT: (&str, &str) = (
    "textures/miltary_wall/concrete_m01",
    "textures/miltary_wall/concrete_m01",
);
pub(super) const PLATFORM: (&str, &str) = (
    "textures/miltary_wall/concrete_c05",
    "textures/miltary_wall/concrete_c05",
);

pub(super) fn fmt_f(v: f32) -> String {
    let r = (v * 100.0).round() / 100.0;
    if r == 0.0 {
        "0".to_owned()
    } else {
        format!("{r}")
    }
}

pub(super) fn fmt_axis(v: f32) -> String {
    let r = (v * 10_000.0).round() / 10_000.0;
    if r == 0.0 {
        "0".to_owned()
    } else {
        format!("{r}")
    }
}

/// Oriented box brush (yaw about +Z) in TrenchBroom Valve 220 format.
pub(super) fn push_obb_brush(
    out: &mut String,
    center: Vec3,
    half: Vec3,
    yaw: f32,
    shaders: (&str, &str),
) {
    let u = Vec3::new(yaw.cos(), yaw.sin(), 0.0);
    let v = Vec3::new(-yaw.sin(), yaw.cos(), 0.0);
    let z = Vec3::Z;
    let faces = [
        (u * half.x, v, z),
        (-u * half.x, z, v),
        (v * half.y, z, u),
        (-v * half.y, u, z),
        (z * half.z, u, v),
        (-z * half.z, v, u),
    ];
    out.push_str("{\n");
    for (offset, t1, t2) in faces {
        let p0 = center + offset;
        let p1 = p0 + t2 * 64.0;
        let p2 = p0 + t1 * 64.0;
        let n = offset.normalize_or_zero();
        let (shader, tu, tv) = if n.z.abs() > 0.5 {
            (shaders.0, u, -v)
        } else {
            (shaders.1, z.cross(n), -z)
        };
        let _ = writeln!(
            out,
            "( {} {} {} ) ( {} {} {} ) ( {} {} {} ) {shader} [ {} {} {} 0 ] [ {} {} {} 0 ] 0 0.5 0.5",
            fmt_f(p0.x),
            fmt_f(p0.y),
            fmt_f(p0.z),
            fmt_f(p1.x),
            fmt_f(p1.y),
            fmt_f(p1.z),
            fmt_f(p2.x),
            fmt_f(p2.y),
            fmt_f(p2.z),
            fmt_axis(tu.x),
            fmt_axis(tu.y),
            fmt_axis(tu.z),
            fmt_axis(tv.x),
            fmt_axis(tv.y),
            fmt_axis(tv.z),
        );
    }
    out.push_str("}\n");
}

/// Wall brush standing on the terrain: bottom sunk below the lowest sample, top `height` above
/// the mean ground.
pub(super) fn push_ground_wall(
    t: &Terrain,
    out: &mut String,
    obb: &Obb,
    height: f32,
    shaders: (&str, &str),
) {
    let samples = obb.samples();
    let lo = samples
        .iter()
        .map(|p| t.height.sample(p.x, p.y))
        .fold(f32::INFINITY, f32::min);
    let mean = samples
        .iter()
        .map(|p| t.height.sample(p.x, p.y))
        .sum::<f32>()
        / samples.len() as f32;
    let z0 = lo - 32.0;
    let z1 = mean + height;
    let yaw = obb.u.y.atan2(obb.u.x);
    push_obb_brush(
        out,
        obb.c.extend((z0 + z1) * 0.5),
        Vec3::new(obb.half.x, obb.half.y, (z1 - z0) * 0.5),
        yaw,
        shaders,
    );
}

/// Emit trapezoidal `CONTENTS_WATER` river segments spanning `±RIVER_WATER_END_Y`.
pub(super) fn push_river_water_brushes(out: &mut String) {
    const SEGMENTS: usize = 48;
    const HALF_W: f32 = 740.0;
    let z_top = RIVER_WATER_Z;
    let z_bot = RIVER_BED_Z - 64.0;
    let y_min = -RIVER_WATER_END_Y;
    let dy = (2.0 * RIVER_WATER_END_Y) / SEGMENTS as f32;
    let nodraw = "common/nodraw";
    let water = stock::WATER_SHADER;
    let plane_line = |out: &mut String,
                      p0: Vec3,
                      p1: Vec3,
                      p2: Vec3,
                      shader: &str,
                      u: Vec3,
                      v: Vec3,
                      scale: f32| {
        let _ = writeln!(
            out,
            "( {} {} {} ) ( {} {} {} ) ( {} {} {} ) {shader} [ {} {} {} 0 ] [ {} {} {} 0 ] 0 {scale} {scale}",
            fmt_f(p0.x),
            fmt_f(p0.y),
            fmt_f(p0.z),
            fmt_f(p1.x),
            fmt_f(p1.y),
            fmt_f(p1.z),
            fmt_f(p2.x),
            fmt_f(p2.y),
            fmt_f(p2.z),
            fmt_axis(u.x),
            fmt_axis(u.y),
            fmt_axis(u.z),
            fmt_axis(v.x),
            fmt_axis(v.y),
            fmt_axis(v.z),
        );
    };
    for i in 0..SEGMENTS {
        let y0 = y_min + i as f32 * dy;
        let y1 = y0 + dy;
        let x0 = river_x(y0);
        let x1 = river_x(y1);
        out.push_str("{\n");
        plane_line(
            out,
            Vec3::new(x0, y0, z_top),
            Vec3::new(x0, y1, z_top),
            Vec3::new(x0 + 64.0, y0, z_top),
            water,
            Vec3::X,
            Vec3::NEG_Y,
            1.0,
        );
        plane_line(
            out,
            Vec3::new(x0, y0, z_bot),
            Vec3::new(x0 + 64.0, y0, z_bot),
            Vec3::new(x0, y1, z_bot),
            nodraw,
            Vec3::X,
            Vec3::NEG_Y,
            1.0,
        );
        plane_line(
            out,
            Vec3::new(x1, y1, z_bot),
            Vec3::new(x1 + 64.0, y1, z_bot),
            Vec3::new(x1, y1, z_top),
            nodraw,
            Vec3::X,
            Vec3::NEG_Z,
            1.0,
        );
        plane_line(
            out,
            Vec3::new(x0, y0, z_bot),
            Vec3::new(x0, y0, z_top),
            Vec3::new(x0 + 64.0, y0, z_bot),
            nodraw,
            Vec3::X,
            Vec3::NEG_Z,
            1.0,
        );
        let ea = Vec3::new(x0 + HALF_W, y0, z_bot);
        let eb = Vec3::new(x1 + HALF_W, y1, z_bot);
        plane_line(
            out,
            ea,
            ea + Vec3::Z * 64.0,
            eb,
            nodraw,
            Vec3::Y,
            Vec3::NEG_Z,
            1.0,
        );
        let wa = Vec3::new(x0 - HALF_W, y0, z_bot);
        let wb = Vec3::new(x1 - HALF_W, y1, z_bot);
        plane_line(
            out,
            wa,
            wb,
            wa + Vec3::Z * 64.0,
            nodraw,
            Vec3::Y,
            Vec3::NEG_Z,
            1.0,
        );
        out.push_str("}\n");
    }
}

/// Emit solid fortifications and `common/clip` barriers sealing both ends of the valley river.
pub(super) fn push_river_end_barriers(out: &mut String) {
    const CLIP: (&str, &str) = ("common/clip", "common/clip");
    for sign in [-1.0_f32, 1.0] {
        let y_bar = sign * RIVER_END_Y;
        let rx = river_x(y_bar);
        let dx_dy = (river_x(y_bar + 128.0) - river_x(y_bar - 128.0)) / 256.0;
        let out_dir = Vec2::new(sign * dx_dy, sign).normalize();
        let across = out_dir.perp();
        let base = Vec2::new(rx, y_bar);
        let yaw_across = across.y.atan2(across.x);

        let clip_bot = RIVER_BED_Z - 64.0;
        let clip_top = RIVER_WATER_Z + 1_280.0;
        push_obb_brush(
            out,
            (base + out_dir * 24.0).extend((clip_bot + clip_top) * 0.5),
            Vec3::new(1_500.0, 28.0, (clip_top - clip_bot) * 0.5),
            yaw_across,
            CLIP,
        );

        let abut_bot = RIVER_BED_Z - 64.0;
        let abut_top = FLOODPLAIN_Z + 112.0;
        for side in [-1.0_f32, 1.0] {
            push_obb_brush(
                out,
                (base + across * (side * 470.0)).extend((abut_bot + abut_top) * 0.5),
                Vec3::new(92.0, 72.0, (abut_top - abut_bot) * 0.5),
                yaw_across,
                BRIDGE_STONE,
            );
        }

        let pylon_bot = RIVER_BED_Z - 48.0;
        let pylon_top = RIVER_WATER_Z + 76.0;
        for side in [-1.0_f32, 1.0] {
            push_obb_brush(
                out,
                (base + across * (side * 165.0) + out_dir * 12.0)
                    .extend((pylon_bot + pylon_top) * 0.5),
                Vec3::new(24.0, 24.0, (pylon_top - pylon_bot) * 0.5),
                yaw_across,
                BRIDGE_STONE,
            );
        }

        let dam_center = base + out_dir * 860.0;
        let dam_bot = RIVER_BED_Z - 64.0;
        let dam_top = RIVER_WATER_Z + 440.0;
        push_obb_brush(
            out,
            dam_center.extend((dam_bot + dam_top) * 0.5),
            Vec3::new(1_150.0, 96.0, (dam_top - dam_bot) * 0.5),
            yaw_across,
            BRIDGE_STONE,
        );
        let but_top = dam_top - 36.0;
        for &u in &[-340.0_f32, -110.0, 110.0, 340.0] {
            push_obb_brush(
                out,
                (dam_center + across * u - out_dir * 110.0).extend((dam_bot + but_top) * 0.5),
                Vec3::new(36.0, 56.0, (but_top - dam_bot) * 0.5),
                yaw_across,
                REVETMENT,
            );
        }
    }
}

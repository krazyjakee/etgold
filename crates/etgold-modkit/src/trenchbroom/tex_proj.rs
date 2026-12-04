use glam::DVec3;

/// World-space texture projection of a brush face in **texel** units: a point `p` maps to
/// `(dot(p, s.xyz) + s.w, dot(p, t.xyz) + t.w)`; divide by the texture size for UVs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TexProjection {
    /// S axis `[x, y, z, offset]`.
    pub s: [f32; 4],
    /// T axis `[x, y, z, offset]`.
    pub t: [f32; 4],
}

/// q3map2 `baseaxis` table: `(face normal, s axis, t axis)` for floor, ceiling, west, east,
/// south and north faces.
const BASE_AXES: [[[f64; 3]; 3]; 6] = [
    [[0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, -1.0, 0.0]],
    [[0.0, 0.0, -1.0], [1.0, 0.0, 0.0], [0.0, -1.0, 0.0]],
    [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]],
    [[-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]],
    [[0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, -1.0]],
    [[0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, -1.0]],
];

/// Quake 3 standard brush-face projection (q3map2 `QuakeTextureVecs`): the axial plane closest
/// to `normal`, rotated by `rotate` degrees, scaled by `1 / scale` and shifted by `shift` texels.
#[must_use]
pub fn quake_texture_projection(
    normal: DVec3,
    shift: [f64; 2],
    rotate: f64,
    scale: [f64; 2],
) -> Option<TexProjection> {
    let mut best = 0;
    let mut best_dot = 0.0;
    for (i, axes) in BASE_AXES.iter().enumerate() {
        let d = normal.dot(DVec3::from_array(axes[0]));
        if d > best_dot {
            best_dot = d;
            best = i;
        }
    }
    let mut vecs = [BASE_AXES[best][1], BASE_AXES[best][2]];
    let (sinv, cosv) = match rotate {
        0.0 => (0.0, 1.0),
        90.0 => (1.0, 0.0),
        180.0 => (0.0, -1.0),
        270.0 => (-1.0, 0.0),
        r => r.to_radians().sin_cos(),
    };
    let axis_of = |v: [f64; 3]| {
        if v[0] != 0.0 {
            0
        } else if v[1] != 0.0 {
            1
        } else {
            2
        }
    };
    let sv = axis_of(vecs[0]);
    let tv = axis_of(vecs[1]);
    for v in &mut vecs {
        let ns = cosv * v[sv] - sinv * v[tv];
        let nt = sinv * v[sv] + cosv * v[tv];
        v[sv] = ns;
        v[tv] = nt;
    }
    let scale = scale.map(|s| if s == 0.0 { 1.0 } else { s });
    let axis = |v: [f64; 3], sc: f64, off: f64| {
        [
            (v[0] / sc) as f32,
            (v[1] / sc) as f32,
            (v[2] / sc) as f32,
            off as f32,
        ]
    };
    let proj = TexProjection {
        s: axis(vecs[0], scale[0], shift[0]),
        t: axis(vecs[1], scale[1], shift[1]),
    };
    proj.s
        .iter()
        .chain(proj.t.iter())
        .all(|v| v.is_finite())
        .then_some(proj)
}

/// Texture projection from the numeric parameters after a face's shader name: Quake 3 standard
/// (`xoff yoff rot xscale yscale [flags...]`) or Valve 220 (`[ ux uy uz uoff ] [ vx vy vz voff ]
/// rot xscale yscale`).
pub(super) fn face_projection(
    normal: DVec3,
    valve: &[f64],
    plain: &[f64],
) -> Option<TexProjection> {
    if valve.len() >= 8 {
        let sx = plain.get(1).copied().filter(|v| *v != 0.0).unwrap_or(1.0);
        let sy = plain.get(2).copied().filter(|v| *v != 0.0).unwrap_or(1.0);
        let proj = TexProjection {
            s: [
                (valve[0] / sx) as f32,
                (valve[1] / sx) as f32,
                (valve[2] / sx) as f32,
                valve[3] as f32,
            ],
            t: [
                (valve[4] / sy) as f32,
                (valve[5] / sy) as f32,
                (valve[6] / sy) as f32,
                valve[7] as f32,
            ],
        };
        return proj
            .s
            .iter()
            .chain(proj.t.iter())
            .all(|v| v.is_finite())
            .then_some(proj);
    }
    if plain.len() >= 5 {
        return quake_texture_projection(
            normal,
            [plain[0], plain[1]],
            plain[2],
            [plain[3], plain[4]],
        );
    }
    None
}

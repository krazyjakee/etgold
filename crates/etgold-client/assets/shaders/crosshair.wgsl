// ETGold GPU SDF procedural crosshair (`bevy_ui` `UiMaterial`).
// Renders resolution-independent, analytically anti-aliased custom and fallback crosshairs
// with exact mirror symmetry, seamless full-cross intersections, and crisp outlines.

struct CrosshairParams {
    // x = quad box size (logical px), y = cross arm width (px), z = cross arm length (px),
    // w = cross gap from centre to inner arm edge (px).
    cross_geom: vec4<f32>,
    // x = cross outline width (px), y = dot diameter (px), z = dot outline width (px), w = unused.
    dot_geom: vec4<f32>,
    // Linear RGBA colours.
    cross_color: vec4<f32>,
    cross_outline_color: vec4<f32>,
    dot_color: vec4<f32>,
    dot_outline_color: vec4<f32>,
    // x = FLAG_* bitmask.
    flags: vec4<u32>,
};

@group(1) @binding(0)
var<uniform> params: CrosshairParams;

const FLAG_HAS_CROSS: u32 = 1u;
const FLAG_HAS_DOT: u32 = 2u;
const FLAG_FULL_CROSS: u32 = 4u;
const FLAG_CROSS_ROUNDED: u32 = 8u;
const FLAG_DOT_ROUNDED: u32 = 16u;

fn sd_box(p: vec2<f32>, half_extents: vec2<f32>) -> f32 {
    let q = abs(p) - half_extents;
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0);
}

// Evaluates premultiplied linear RGBA `(rgb * a, a)` for an SDF shape with an exterior outline.
fn shade_outlined(
    d_fill: f32,
    d_outer: f32,
    outline_w: f32,
    fill_col: vec4<f32>,
    outline_col: vec4<f32>,
    px: f32,
) -> vec4<f32> {
    let fill_cov = clamp(0.5 - d_fill / px, 0.0, 1.0);
    let fill_a = fill_col.a * fill_cov;
    var out_a = 0.0;
    if outline_w > 0.001 && outline_col.a > 0.001 {
        let outer_cov = clamp(0.5 - d_outer / px, 0.0, 1.0);
        out_a = outline_col.a * max(outer_cov - fill_cov, 0.0);
    }
    let rgb = fill_col.rgb * fill_a + outline_col.rgb * out_a;
    return vec4<f32>(rgb, fill_a + out_a);
}

@fragment
fn fragment(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let box_size = params.cross_geom.x;
    let p = (uv - vec2<f32>(0.5)) * box_size;
    // Physical pixel width in logical pixel units (handles 1x / 1.5x / 2x HiDPI automatically).
    let px = max(fwidth(p.x), 0.25);
    let flags = params.flags.x;

    var cross_premul = vec4<f32>(0.0);
    if (flags & FLAG_HAS_CROSS) != 0u && params.cross_geom.y > 0.01 && params.cross_geom.z > 0.01 {
        let hw = params.cross_geom.y * 0.5;
        let arm_len = params.cross_geom.z;
        let gap = params.cross_geom.w;
        let outline_w = params.dot_geom.x;
        let rounded = (flags & FLAG_CROSS_ROUNDED) != 0u;

        var d_fill: f32;
        var d_outer: f32;
        if (flags & FLAG_FULL_CROSS) != 0u {
            let span = hw + arm_len;
            d_fill = min(
                sd_box(p, vec2<f32>(span, hw)),
                sd_box(p, vec2<f32>(hw, span)),
            );
            if rounded {
                d_outer = d_fill - outline_w;
            } else {
                let o_span = span + outline_w;
                let o_hw = hw + outline_w;
                d_outer = min(
                    sd_box(p, vec2<f32>(o_span, o_hw)),
                    sd_box(p, vec2<f32>(o_hw, o_span)),
                );
            }
        } else {
            let q = abs(p);
            let center = gap + arm_len * 0.5;
            let half_arm = arm_len * 0.5;
            d_fill = min(
                sd_box(q - vec2<f32>(center, 0.0), vec2<f32>(half_arm, hw)),
                sd_box(q - vec2<f32>(0.0, center), vec2<f32>(hw, half_arm)),
            );
            if rounded {
                d_outer = d_fill - outline_w;
            } else {
                d_outer = min(
                    sd_box(
                        q - vec2<f32>(center, 0.0),
                        vec2<f32>(half_arm + outline_w, hw + outline_w),
                    ),
                    sd_box(
                        q - vec2<f32>(0.0, center),
                        vec2<f32>(hw + outline_w, half_arm + outline_w),
                    ),
                );
            }
        }
        cross_premul = shade_outlined(
            d_fill,
            d_outer,
            outline_w,
            params.cross_color,
            params.cross_outline_color,
            px,
        );
    }

    var dot_premul = vec4<f32>(0.0);
    if (flags & FLAG_HAS_DOT) != 0u && params.dot_geom.y > 0.01 {
        let r = params.dot_geom.y * 0.5;
        let outline_w = params.dot_geom.z;
        let rounded = (flags & FLAG_DOT_ROUNDED) != 0u;
        var d_fill: f32;
        var d_outer: f32;
        if rounded {
            d_fill = length(p) - r;
            d_outer = d_fill - outline_w;
        } else {
            d_fill = sd_box(p, vec2<f32>(r, r));
            d_outer = sd_box(p, vec2<f32>(r + outline_w, r + outline_w));
        }
        dot_premul = shade_outlined(
            d_fill,
            d_outer,
            outline_w,
            params.dot_color,
            params.dot_outline_color,
            px,
        );
    }

    // Porter-Duff: dot over cross.
    let out_rgb = dot_premul.rgb + cross_premul.rgb * (1.0 - dot_premul.a);
    let out_a = dot_premul.a + cross_premul.a * (1.0 - dot_premul.a);
    if out_a <= 0.0005 {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(out_rgb / out_a, out_a);
}

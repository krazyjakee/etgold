// ETGold GPU SDF WWII sniper scope & binocular optics (`bevy_ui` `UiMaterial`).
// Renders resolution-independent, analytically anti-aliased optical apertures, machined
// ocular bezels, subtle eye-relief vignetting, variable-zoom rim gauges, and weapon-authentic
// reticles (German #1 tapered post, duplex crosshair, precision dot, and binocular mil-scale).

struct ScopeParams {
    // x = viewport width (logical px), y = viewport height (logical px),
    // z = reticle line thickness (logical px), w = center dot diameter (logical px).
    viewport_and_thickness: vec4<f32>,
    // x = aim_spread (0..1, 0 = steady, 1 = full sway/unsteady),
    // y = zoom_fraction (0..1, 0 = widest zoom, 1 = tightest zoom, < 0 = fixed zoom),
    // z = optical_vignette (0..1, eye-relief rim shadow strength),
    // w = unused.
    optics: vec4<f32>,
    // Linear RGBA of reticle lines / posts.
    reticle_color: vec4<f32>,
    // Linear RGBA of center dot.
    dot_color: vec4<f32>,
    // x = mode (0 = sniper scope, 1 = binoculars),
    // y = style (0 = Plain, 1 = Cross, 2 = Post, 3 = Dot),
    // z = FLAG_* bitmask,
    // w = unused.
    mode_style_flags: vec4<u32>,
};

@group(1) @binding(0)
var<uniform> params: ScopeParams;

const MODE_SCOPE: u32 = 0u;
const MODE_BINOC: u32 = 1u;

const STYLE_PLAIN: u32 = 0u;
const STYLE_CROSS: u32 = 1u;
const STYLE_POST: u32 = 2u;
const STYLE_DOT: u32 = 3u;

const FLAG_SHOW_DOT: u32 = 1u;
const FLAG_SHOW_ZOOM_ARC: u32 = 2u;
const FLAG_SHOW_STADIA: u32 = 4u;

const PI: f32 = 3.14159265;

fn sd_box(p: vec2<f32>, half_extents: vec2<f32>) -> f32 {
    let q = abs(p) - half_extents;
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0);
}

// Exact SDF of a vertically aligned symmetric trapezoid centered on x = 0,
// spanning y in [y_top, y_bot] (y increases downward) with half-widths r_top and r_bot.
fn sd_trapezoid_v(p: vec2<f32>, y_top: f32, y_bot: f32, r_top: f32, r_bot: f32) -> f32 {
    let he = (y_bot - y_top) * 0.5;
    let yc = (y_top + y_bot) * 0.5;
    let q = vec2<f32>(abs(p.x), p.y - yc);
    let k1 = vec2<f32>(r_bot, he);
    let k2 = vec2<f32>(r_bot - r_top, 2.0 * he);
    let ca = vec2<f32>(
        q.x - min(q.x, select(r_top, r_bot, q.y > 0.0)),
        abs(q.y) - he,
    );
    let cb = q - k1 + k2 * clamp(dot(k1 - q, k2) / max(dot(k2, k2), 1e-6), 0.0, 1.0);
    let s = select(1.0, -1.0, cb.x < 0.0 && ca.y < 0.0);
    return s * sqrt(min(dot(ca, ca), dot(cb, cb)));
}

// Exact SDF of a horizontally aligned symmetric trapezoid mirrored across x = 0,
// spanning |x| in [x_inner, x_outer] with half-heights r_inner and r_outer.
fn sd_trapezoid_h_sym(p: vec2<f32>, x_inner: f32, x_outer: f32, r_inner: f32, r_outer: f32) -> f32 {
    return sd_trapezoid_v(vec2<f32>(p.y, abs(p.x)), x_inner, x_outer, r_inner, r_outer);
}

// Porter-Duff `src` over `dst` in premultiplied linear RGBA.
fn blend_over(dst: vec4<f32>, src: vec4<f32>) -> vec4<f32> {
    return src + dst * (1.0 - src.a);
}

// Evaluates the sniper scope reticle SDF (returns distance in logical px).
fn scope_reticle_sdf(p: vec2<f32>, r_tube: f32, lw: f32, style: u32, show_stadia: bool) -> f32 {
    var d = 1e6;
    let outer_end = r_tube + 8.0;

    if style == STYLE_POST {
        // Authentic WWII German #1 tapered post (K43 ZF4 / M1 Garand M82).
        let gap = r_tube * 0.135;
        let shoulder_x = r_tube * 0.34;
        let taper_x = r_tube * 0.31;
        let thin_hh = lw * 0.48;
        let thick_hh = lw * 1.15;

        // Horizontal stadia bars (left & right symmetric).
        let d_h_inner = sd_box(
            vec2<f32>(abs(p.x) - (gap + taper_x) * 0.5, p.y),
            vec2<f32>((taper_x - gap) * 0.5, thin_hh),
        );
        let d_h_taper = sd_trapezoid_h_sym(p, taper_x, shoulder_x, thin_hh, thick_hh);
        let d_h_outer = sd_box(
            vec2<f32>(abs(p.x) - (shoulder_x + outer_end) * 0.5, p.y),
            vec2<f32>((outer_end - shoulder_x) * 0.5, thick_hh),
        );
        d = min(d_h_inner, min(d_h_taper, d_h_outer));

        // Vertical bottom tapered needle post reaching (0, 0).
        let tip_len = r_tube * 0.068;
        let stem_end = r_tube * 0.31;
        let post_start = r_tube * 0.34;
        let tip_hw = max(lw * 0.12, 0.32);
        let stem_hw = lw * 0.62;
        let post_hw = lw * 1.25;

        let d_v_tip = sd_trapezoid_v(p, 0.0, tip_len, tip_hw, stem_hw);
        let d_v_stem = sd_box(
            vec2<f32>(p.x, p.y - (tip_len + stem_end) * 0.5),
            vec2<f32>(stem_hw, (stem_end - tip_len) * 0.5),
        );
        let d_v_shoulder = sd_trapezoid_v(p, stem_end, post_start, stem_hw, post_hw);
        let d_v_outer = sd_box(
            vec2<f32>(p.x, p.y - (post_start + outer_end) * 0.5),
            vec2<f32>(post_hw, (outer_end - post_start) * 0.5),
        );
        d = min(d, min(min(d_v_tip, d_v_stem), min(d_v_shoulder, d_v_outer)));

        if show_stadia {
            // Delicate etched rangefinder graduation notches on the inner horizontal bars
            // and a subtle lead notch on the vertical stem.
            let tick_hw = max(lw * 0.30, 0.45);
            let tick_hh = lw * 1.45;
            let t1 = sd_box(vec2<f32>(abs(p.x) - r_tube * 0.20, p.y), vec2<f32>(tick_hw, tick_hh));
            let t2 = sd_box(vec2<f32>(abs(p.x) - r_tube * 0.265, p.y), vec2<f32>(tick_hw, tick_hh * 1.25));
            let v_tick = sd_box(
                vec2<f32>(p.x, p.y - r_tube * 0.185),
                vec2<f32>(lw * 1.7, tick_hw),
            );
            d = min(d, min(min(t1, t2), v_tick));
        }
    } else if style == STYLE_CROSS {
        // Authentic WWII FG42 ZFG42 duplex crosshair (seamless intersection, zero overlap).
        let fine_hw = lw * 0.45;
        let thick_hw = lw * 1.10;
        let taper_start = r_tube * 0.36;
        let shoulder = r_tube * 0.39;

        // Continuous fine inner crosshairs.
        let d_fine_h = sd_box(p, vec2<f32>(outer_end, fine_hw));
        let d_fine_v = sd_box(p, vec2<f32>(fine_hw, outer_end));
        d = min(d_fine_h, d_fine_v);

        // Heavy outer duplex posts with chamfered transitions on all 4 arms.
        let d_h_taper = sd_trapezoid_h_sym(p, taper_start, shoulder, fine_hw, thick_hw);
        let d_h_outer = sd_box(
            vec2<f32>(abs(p.x) - (shoulder + outer_end) * 0.5, p.y),
            vec2<f32>((outer_end - shoulder) * 0.5, thick_hw),
        );
        let d_v_taper = sd_trapezoid_v(
            vec2<f32>(p.x, abs(p.y)),
            taper_start,
            shoulder,
            fine_hw,
            thick_hw,
        );
        let d_v_outer = sd_box(
            vec2<f32>(p.x, abs(p.y) - (shoulder + outer_end) * 0.5),
            vec2<f32>(thick_hw, (outer_end - shoulder) * 0.5),
        );
        d = min(d, min(min(d_h_taper, d_h_outer), min(d_v_taper, d_v_outer)));

        if show_stadia {
            let tick_hw = max(lw * 0.28, 0.45);
            let tick_hh = lw * 1.35;
            let q = abs(p);
            let hx1 = sd_box(q - vec2<f32>(r_tube * 0.12, 0.0), vec2<f32>(tick_hw, tick_hh));
            let hx2 = sd_box(q - vec2<f32>(r_tube * 0.24, 0.0), vec2<f32>(tick_hw, tick_hh * 1.3));
            let vy1 = sd_box(q - vec2<f32>(0.0, r_tube * 0.12), vec2<f32>(tick_hh, tick_hw));
            let vy2 = sd_box(q - vec2<f32>(0.0, r_tube * 0.24), vec2<f32>(tick_hh * 1.3, tick_hw));
            d = min(d, min(min(hx1, hx2), min(vy1, vy2)));
        }
    }

    return d;
}

// Evaluates the binocular military mil-scale stadia reticle SDF.
fn binoc_reticle_sdf(p: vec2<f32>, scale: f32) -> f32 {
    let hw = max(0.65 * scale, 0.55);
    let q = abs(p);

    // Classic W:ET binocular stadia bar (348 virtual px wide, tall 56 px center post,
    // graduated rangefinder ticks at 42 / 86 / 132 virtual px + fine half-mil ticks).
    let d_h = sd_box(p, vec2<f32>(174.0 * scale, hw));
    let d_center = sd_box(p, vec2<f32>(hw, 28.0 * scale));
    let d_t1 = sd_box(q - vec2<f32>(42.0 * scale, 0.0), vec2<f32>(hw, 7.0 * scale));
    let d_t2 = sd_box(q - vec2<f32>(86.0 * scale, 0.0), vec2<f32>(hw, 15.0 * scale));
    let d_t3 = sd_box(q - vec2<f32>(132.0 * scale, 0.0), vec2<f32>(hw, 7.0 * scale));

    // Fine half-mil sub-graduations and center elevation ticks.
    let sub_hw = max(0.45 * scale, 0.45);
    let d_s1 = sd_box(q - vec2<f32>(21.0 * scale, 0.0), vec2<f32>(sub_hw, 3.8 * scale));
    let d_s2 = sd_box(q - vec2<f32>(64.0 * scale, 0.0), vec2<f32>(sub_hw, 3.8 * scale));
    let d_s3 = sd_box(q - vec2<f32>(109.0 * scale, 0.0), vec2<f32>(sub_hw, 3.8 * scale));
    let d_s4 = sd_box(q - vec2<f32>(153.0 * scale, 0.0), vec2<f32>(sub_hw, 3.8 * scale));
    let d_ev = sd_box(q - vec2<f32>(0.0, 14.0 * scale), vec2<f32>(5.5 * scale, sub_hw));

    return min(
        min(min(d_h, d_center), min(min(d_t1, d_t2), d_t3)),
        min(min(min(d_s1, d_s2), min(d_s3, d_s4)), d_ev),
    );
}

// Draws a sleek etched variable-zoom arc gauge along the lower-right rim of an ocular tube.
fn zoom_arc_premul(
    p_rel: vec2<f32>,
    arc_r: f32,
    arc_hw: f32,
    zoom_frac: f32,
    px: f32,
) -> vec4<f32> {
    let r = length(p_rel);
    let ang = atan2(p_rel.y, p_rel.x); // 0 = right (+X), +PI/2 = down (+Y)
    let a0 = 0.36; // ~21 deg
    let a1 = 1.18; // ~68 deg
    if ang < a0 - 0.06 || ang > a1 + 0.06 {
        return vec4<f32>(0.0);
    }
    let d_rad = abs(r - arc_r) - arc_hw;
    let t = (ang - a0) / (a1 - a0);
    let d_ang = max(a0 - ang, ang - a1) * arc_r;
    let d_track = max(d_rad, d_ang);
    let track_cov = clamp(0.5 - d_track / px, 0.0, 1.0);

    // Fill grows bottom-to-top along the lower-right arc as magnification increases.
    let fill_start = a1 - clamp(zoom_frac, 0.0, 1.0) * (a1 - a0);
    let d_fill_ang = max(fill_start - ang, ang - a1) * arc_r;
    let d_fill = max(d_rad, d_fill_ang);
    let fill_cov = clamp(0.5 - d_fill / px, 0.0, 1.0);

    // 5 subtle radial tick notches along the outer edge of the arc.
    let tick_pos = fract(t * 4.0 + 0.5) - 0.5;
    let d_tick_ang = abs(tick_pos) * ((a1 - a0) * 0.25) * arc_r - max(arc_hw * 0.45, 0.65);
    let d_tick_rad = abs(r - (arc_r + arc_hw * 1.7)) - arc_hw * 1.1;
    let d_tick = max(max(d_tick_ang, d_tick_rad), d_ang - 1.5);
    let tick_cov = clamp(0.5 - d_tick / px, 0.0, 1.0);

    let track_col = vec4<f32>(0.18, 0.19, 0.20, 0.38);
    let fill_col = vec4<f32>(0.68, 0.50, 0.18, 0.85);
    let tick_col = vec4<f32>(0.36, 0.34, 0.30, 0.45);

    var acc = vec4<f32>(track_col.rgb * (track_col.a * track_cov), track_col.a * track_cov);
    let fill_a = fill_col.a * fill_cov;
    acc = blend_over(acc, vec4<f32>(fill_col.rgb * fill_a, fill_a));
    let tick_a = tick_col.a * tick_cov;
    acc = blend_over(acc, vec4<f32>(tick_col.rgb * tick_a, tick_a));
    return acc;
}

@fragment
fn fragment(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let size = max(params.viewport_and_thickness.xy, vec2<f32>(1.0));
    let p = (uv - vec2<f32>(0.5)) * size;
    let px = max(fwidth(p.x), 0.25);

    let mode = params.mode_style_flags.x;
    let style = params.mode_style_flags.y;
    let flags = params.mode_style_flags.z;
    let show_dot = (flags & FLAG_SHOW_DOT) != 0u;
    let show_zoom_arc = (flags & FLAG_SHOW_ZOOM_ARC) != 0u;
    let show_stadia = (flags & FLAG_SHOW_STADIA) != 0u;

    let lw = max(params.viewport_and_thickness.z, 1.0);
    let dw = max(params.viewport_and_thickness.w, 1.0);
    let spread = clamp(params.optics.x, 0.0, 1.0);
    let zoom_frac = params.optics.y;
    let vignette_strength = clamp(params.optics.z, 0.0, 1.0);

    var d_glass: f32;
    var r_ref: f32;
    var bevel_w: f32;
    var rim_norm: f32;
    var catchlight: f32;
    var arc_origin = vec2<f32>(0.0);

    if mode == MODE_BINOC {
        let r_binoc = min(size.y * 0.43, size.x * 0.30);
        let sep = r_binoc * 0.62;
        let pl = p - vec2<f32>(-sep, 0.0);
        let pr = p - vec2<f32>(sep, 0.0);
        let d_l = length(pl) - r_binoc;
        let d_r = length(pr) - r_binoc;
        // Smooth optical bridge where the two eyepieces meet.
        let k = r_binoc * 0.06;
        let h = max(k - abs(d_l - d_r), 0.0) / max(k, 1e-4);
        d_glass = min(d_l, d_r) - h * h * k * 0.25;
        r_ref = r_binoc;
        bevel_w = max(r_binoc * 0.017, 2.5);
        rim_norm = clamp(1.0 + d_glass / max(r_binoc, 1.0), 0.0, 1.0);
        let active_rel = select(pl, pr, d_r < d_l);
        let n = active_rel / max(length(active_rel), 1e-4);
        catchlight = 0.5 + 0.5 * dot(n, vec2<f32>(-0.55, -0.83));
        arc_origin = vec2<f32>(sep, 0.0);
    } else {
        let base_r = min(size.x, size.y) * 0.485;
        // Subtle tactile eye-box tightening under recoil/movement sway (never obscures center).
        let r_tube = base_r * (1.0 - 0.018 * spread);
        let r = length(p);
        d_glass = r - r_tube;
        r_ref = r_tube;
        bevel_w = max(base_r * 0.016, 2.5);
        rim_norm = clamp(r / max(r_tube, 1.0), 0.0, 1.0);
        let n = p / max(r, 1e-4);
        catchlight = 0.5 + 0.5 * dot(n, vec2<f32>(-0.55, -0.83));
        arc_origin = vec2<f32>(0.0);
    }

    // 1. Inside-glass eye-relief rim shadow & ultra-subtle WWII anti-reflective glass glint.
    // The inner 84% of the lens stays 100% pure crystal clear (zero tint, zero dimming).
    let glass_cov = clamp(0.5 - d_glass / px, 0.0, 1.0);
    var acc = vec4<f32>(0.0);
    if glass_cov > 0.001 && vignette_strength > 0.001 {
        let vig_start = 0.84 - 0.04 * spread;
        let t_vig = smoothstep(vig_start, 1.0, rim_norm);
        let vig_a = t_vig * t_vig * (0.68 + 0.14 * spread) * vignette_strength * glass_cov;
        acc = vec4<f32>(0.0, 0.0, 0.0, vig_a);

        // Faint cool-green optical coating reflection strictly along the top-left outer rim.
        let glint_band = smoothstep(0.91, 0.985, rim_norm) * (1.0 - smoothstep(0.985, 1.0, rim_norm));
        let cl = clamp(catchlight, 0.0, 1.0);
        let glint_a = glint_band * (cl * cl * cl) * 0.065 * vignette_strength * glass_cov;
        let glint_col = vec3<f32>(0.10, 0.24, 0.20);
        acc = blend_over(acc, vec4<f32>(glint_col * glint_a, glint_a));
    }

    // 2. Analytically anti-aliased reticle lines (clipped smoothly inside the glass).
    if glass_cov > 0.001 {
        var d_ret = 1e6;
        if mode == MODE_BINOC {
            let scale = min(size.y / 480.0, size.x / 640.0);
            d_ret = binoc_reticle_sdf(p, scale);
        } else if style == STYLE_POST || style == STYLE_CROSS {
            d_ret = scope_reticle_sdf(p, r_ref, lw, style, show_stadia);
        }
        if d_ret < px * 2.0 {
            let ret_cov = clamp(0.5 - d_ret / px, 0.0, 1.0) * glass_cov;
            let ret_a = params.reticle_color.a * ret_cov;
            acc = blend_over(acc, vec4<f32>(params.reticle_color.rgb * ret_a, ret_a));
        }

        // 3. Precision center dot (Cross, Dot, or Post when dot_color != reticle_color).
        if mode == MODE_SCOPE && show_dot {
            let d_dot = length(p) - dw * 0.5;
            let dot_cov = clamp(0.5 - d_dot / px, 0.0, 1.0) * glass_cov;
            let dot_a = params.dot_color.a * dot_cov;
            acc = blend_over(acc, vec4<f32>(params.dot_color.rgb * dot_a, dot_a));
        }
    }

    // 4. Outer black ocular tube mask + machined dark-gunmetal inner bezel ring.
    let mask_cov = clamp(0.5 + d_glass / px, 0.0, 1.0);
    if mask_cov > 0.001 {
        var tube_rgb = vec3<f32>(0.0);
        if d_glass >= -px && d_glass <= bevel_w + px {
            let b_t = clamp(d_glass / max(bevel_w, 1.0), 0.0, 1.0);
            // Smooth rounded machined metal profile peaking near the middle of the bezel.
            let profile = sin(b_t * PI);
            let bevel_in = smoothstep(-px * 0.5, px * 1.2, d_glass)
                * (1.0 - smoothstep(bevel_w - px * 1.2, bevel_w + px * 0.5, d_glass));
            let steel = mix(vec3<f32>(0.012, 0.013, 0.015), vec3<f32>(0.068, 0.072, 0.078), catchlight);
            tube_rgb = steel * profile * bevel_in;
        }
        acc = blend_over(acc, vec4<f32>(tube_rgb * mask_cov, mask_cov));
    }

    // 5. Etched variable-zoom arc gauge tucked on the outer bezel margin (never blocks view).
    if show_zoom_arc && zoom_frac >= 0.0 {
        let arc_r = r_ref + bevel_w * 2.1;
        let arc_hw = max(r_ref * 0.0045, 1.35);
        let arc = zoom_arc_premul(p - arc_origin, arc_r, arc_hw, zoom_frac, px);
        if arc.a > 0.001 {
            acc = blend_over(acc, arc);
        }
    }

    if acc.a <= 0.0005 {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(acc.rgb / acc.a, acc.a);
}

// ETGold night lighting post-process (`r_expNightLighting`).
//
// Runs on the linear HDR scene colour after bloom and before tonemapping (fullscreen triangle):
//
// 1. Analytic single-scattering lamp glow: for up to 8 visible street-lamp / corona sources the
//    closed-form integral of inverse-square in-scattered radiance along the view ray gives the
//    soft misty halo real lamps have in night air, without volumetric shadow maps. The integral
//    stops at the scene depth so the haze never draws over geometry in front of the lamp (posts,
//    lamp housings, walls), and only the air between the eye and a surface scatters onto it.
// 2. Mesopic / scotopic (Purkinje) vision: below the lamp-lit luminance range, colour drains
//    toward a rod-weighted, cool blue-grey response so moonlit stone reads cold and desaturated
//    while lamp pools keep their full warm colour. Weighted by the sky exposure of the surface
//    under the pixel (roof map lookup at its world position), so only what the night sky can
//    actually reach turns moonlit: dim lamp-lit interiors keep their baked colour.

import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput;

const MAX_LAMPS: u32 = 8u;
const HALF_PI: f32 = 1.5707964;

struct NightLightingPost {
    // x = Purkinje strength (0..1), y = mesopic low luminance, z = mesopic high luminance,
    // w = active lamp count.
    params: vec4<f32>,
    // rgb = luminance-normalized moonlight tint, a = moonlit midrange dimming (0..1).
    moon_tint: vec4<f32>,
    // x = tan(fov_x / 2), y = tan(fov_y / 2), z = maximum glow contribution,
    // w = perspective near plane (Bevy units; infinite reverse-Z: view distance = near / depth).
    proj: vec4<f32>,
    // xyz = lamp position in view space (Bevy units), w = minimum ray distance (bulb radius).
    lamp_pos: array<vec4<f32>, 8>,
    // rgb = lamp scattering radiance scale, a = unused.
    lamp_col: array<vec4<f32>, 8>,
    // Camera world-from-view transform.
    world_from_view: mat4x4<f32>,
    // Roof map bounds: x = origin x, y = origin z, z = 1 / world width, w = 1 / world depth
    // (Bevy space); zero without roof data.
    shelter_bounds: vec4<f32>,
    // x / y = roof depth band, z / w = roof underside clearance band (`column_shelter`).
    shelter_bands: vec4<f32>,
    // x = roof map lookup offset along the surface normal.
    shelter_params: vec4<f32>,
};

@group(0) @binding(0) var screen_texture: texture_2d<f32>;
@group(0) @binding(1) var screen_sampler: sampler;
@group(0) @binding(2) var<uniform> night: NightLightingPost;
@if(MULTISAMPLED)
@group(0) @binding(3) var depth_texture: texture_depth_multisampled_2d;
@else
@group(0) @binding(3) var depth_texture: texture_depth_2d;
// Roof map: r = highest solid surface, g = highest roof underside per column (world Y,
// below `SHELTER_NONE` when the column has none).
@group(0) @binding(4) var shelter_texture: texture_2d<f32>;

const SHELTER_NONE: f32 = -50000.0;

// In-scattered radiance of an isotropic point light along the view ray `dir` (unit, view space)
// from the eye to the first surface at ray distance `t_max`:
// integral_0^t_max 1 / (h^2 + (t - t0)^2) dt = (atan((t_max - t0) / h) + atan(t0 / h)) / h.
fn lamp_scatter(dir: vec3<f32>, lamp: vec4<f32>, t_max: f32) -> f32 {
    let p = lamp.xyz;
    let t0 = dot(p, dir);
    let h2 = max(dot(p, p) - t0 * t0, lamp.w * lamp.w);
    let inv_h = inverseSqrt(h2);
    return max(atan((t_max - t0) * inv_h) + atan(t0 * inv_h), 0.0) * inv_h;
}

// How sheltered (0 = open to the sky, 1 = under a roof) a point at height `y` is in one roof
// map column: well below the column's top surface, or at / below a roof underside. The second
// rule covers ceilings and upper walls of rooms whose roof top was never drawn, where the top
// surface is the ceiling itself. CPU reference: `night_column_shelter` in `render/night.rs`.
fn column_shelter(texel: vec4<f32>, y: f32) -> f32 {
    if texel.r < SHELTER_NONE {
        return 0.0;
    }
    let below_roof = smoothstep(night.shelter_bands.x, night.shelter_bands.y, texel.r - y);
    let below_underside =
        1.0 - smoothstep(night.shelter_bands.z, night.shelter_bands.w, y - texel.g);
    return max(below_roof, below_underside);
}

// Sky exposure (1 = open to the night sky, 0 = under a roof) of a world position: bilinear blend
// of the four surrounding roof map columns' shelter, so the indoor / outdoor transition at
// doorways is soft instead of following the map grid.
fn sky_exposure(world_pos: vec3<f32>) -> f32 {
    let bounds = night.shelter_bounds;
    if bounds.z <= 0.0 || bounds.w <= 0.0 {
        return 1.0;
    }
    let uv = vec2<f32>(
        (world_pos.x - bounds.x) * bounds.z,
        (world_pos.z - bounds.y) * bounds.w,
    );
    if uv.x < 0.0 || uv.y < 0.0 || uv.x > 1.0 || uv.y > 1.0 {
        return 1.0;
    }
    let dims = vec2<i32>(textureDimensions(shelter_texture));
    let texel_pos = uv * vec2<f32>(dims) - vec2<f32>(0.5);
    let base_f = floor(texel_pos);
    let f = texel_pos - base_f;
    let base = vec2<i32>(base_f);
    let hi = max(dims - vec2<i32>(1), vec2<i32>(0));
    let lo = vec2<i32>(0);
    let s00 = column_shelter(textureLoad(shelter_texture, clamp(base, lo, hi), 0), world_pos.y);
    let s10 = column_shelter(
        textureLoad(shelter_texture, clamp(base + vec2<i32>(1, 0), lo, hi), 0),
        world_pos.y,
    );
    let s01 = column_shelter(
        textureLoad(shelter_texture, clamp(base + vec2<i32>(0, 1), lo, hi), 0),
        world_pos.y,
    );
    let s11 = column_shelter(
        textureLoad(shelter_texture, clamp(base + vec2<i32>(1, 1), lo, hi), 0),
        world_pos.y,
    );
    let shelter = mix(mix(s00, s10, f.x), mix(s01, s11, f.x), f.y);
    return 1.0 - clamp(shelter, 0.0, 1.0);
}

@fragment
fn fragment(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let src = textureSample(screen_texture, screen_sampler, in.uv);
    var color = max(src.rgb, vec3<f32>(0.0));

    // View-space position of the opaque surface under this pixel (reverse-Z; sky / far = 0).
    // `ray.z = -1`, so scaling it by the view distance `near / depth` lands on the surface.
    let ndc = vec2<f32>(in.uv.x * 2.0 - 1.0, 1.0 - in.uv.y * 2.0);
    let ray = vec3<f32>(ndc.x * night.proj.x, ndc.y * night.proj.y, -1.0);
    let dir = normalize(ray);
    let raw_depth = textureLoad(depth_texture, vec2<i32>(floor(in.position.xy)), 0);
    let has_surface = raw_depth > 1e-7;
    let view_pos = ray * (max(night.proj.w, 1e-3) / max(raw_depth, 1e-7));
    // Screen-space derivatives give the surface normal (taken here, outside any branch).
    let view_dx = dpdx(view_pos);
    let view_dy = dpdy(view_pos);

    // 1. Lamp in-scattering (added before the vision response so the glow itself is warm).
    let lamp_count = min(u32(night.params.w), MAX_LAMPS);
    if lamp_count > 0u {
        // Ray distance to the surface: the haze stops there.
        var t_max = 1e9;
        if has_surface {
            t_max = length(view_pos);
        }
        var glow = vec3<f32>(0.0);
        for (var i = 0u; i < lamp_count; i += 1u) {
            glow += night.lamp_col[i].rgb * lamp_scatter(dir, night.lamp_pos[i], t_max);
        }
        // Soft-clip so a lamp right in front of the eye never floods the frame.
        let cap = max(night.proj.z, 1e-3);
        glow = glow / (vec3<f32>(1.0) + glow / cap);
        color += glow;
    }

    // 2. Purkinje shift: rods dominate below the mesopic range, blue-weighted and colourless.
    let strength = night.params.x;
    if strength > 0.0 {
        let lum = dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
        // Both Purkinje desaturation and midrange dimming vanish identically for `lum >= params.z`;
        // skip the surface normal reconstruction and 4 `shelter_texture` loads on bright pixels.
        if lum < night.params.z {
            // Moonlight only reaches what the sky can see. The roof map is read a little off the
            // surface along its normal (facing the eye), so a wall is classified by the room or
            // street it faces rather than by its own column. The sky itself is fully exposed.
            var exposure = 1.0;
            if has_surface {
                var normal = cross(view_dx, view_dy);
                let normal_len = length(normal);
                if normal_len > 1e-12 {
                    normal = normal / normal_len;
                    if dot(normal, view_pos) > 0.0 {
                        normal = -normal;
                    }
                } else {
                    normal = vec3<f32>(0.0);
                }
                let probe = view_pos + normal * night.shelter_params.x;
                exposure = sky_exposure((night.world_from_view * vec4<f32>(probe, 1.0)).xyz);
            }

            let rod = max(dot(color, vec3<f32>(0.04, 0.58, 0.38)), 0.0);
            let scotopic = night.moon_tint.rgb * rod;
            let s = (1.0 - smoothstep(night.params.y, night.params.z, lum)) * strength * exposure;
            color = mix(color, scotopic, s);

            // Dim the moonlit midrange (walls, cobbles under moonlight) while leaving deep shadows
            // (readability) and lamp pools (contrast) untouched: widens the lamp/moonlight ratio.
            // Monotonic: the 4x luminance ramp outpaces the <= 25% dimming ramp.
            let band = smoothstep(0.015, 0.06, lum) * (1.0 - smoothstep(0.15, night.params.z, lum));
            color *= 1.0 - night.moon_tint.a * band * exposure;
        }
    }

    return vec4<f32>(color, src.a);
}

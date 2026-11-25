// ETGold W:ET sky material (Bevy 0.20 WESL fragment shader over the default mesh vertex shader).
//
// Draws the `skyParms` farbox, the curved cloud-dome stages (ET:Legacy `R_InitSkyTexCoords`
// texture coordinates + per-stage `tcMod` / `blendFunc` / `rgbGen`), `skyfogvars` fog,
// `r_fastsky`, and opt-in Visual Lab (#201) sky-to-fog horizon blending + `q3map_sun` halo
// analytically from the view direction, so the geometry only has to surround the camera.
// In sky-portal mode it instead shows the `CS_SKYBOXORG` portal camera's render.
// CPU reference: `etgold_shader::sky`.

import bevy_pbr::render::{
    forward_io::VertexOutput,
    mesh_view_bindings::{view, globals},
};
@if(TONEMAP_IN_SHADER) import bevy_core_pipeline::tonemapping::tone_mapping;

struct SkyLayer {
    // x = src blend factor, y = dst blend factor, z = Q3_LAYER_* flags, w = tcGen source
    modes: vec4<u32>,
    // CPU-evaluated rgbGen (rgb) / alphaGen (a) multiplier
    color: vec4<f32>,
    // static affine tcMod: u' = x*u + y*v, v' = z*u + w*v
    tc_matrix: vec4<f32>,
    // xy = static translation, zw = scroll speed
    tc_offset: vec4<f32>,
    // x = rotate rad/s, y = turb amplitude, z = turb frequency, w = turb phase
    tc_anim: vec4<f32>,
};

struct SkyUniform {
    // x = time (s), y = cloud height, z = farbox texel inset, w = active layer count
    params: vec4<f32>,
    // rgb = skyfogvars / fast-sky colour (linear), a = skyfogvars density
    fog: vec4<f32>,
    flags: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
    layers: array<SkyLayer, 3>,
    // Visual Lab (#201): xyz = ET Z-up direction toward q3map_sun, w = halo strength (0 = hidden)
    exp_sun: vec4<f32>,
    // Visual Lab (#201): rgb = linear map horizon/fog colour, a = horizon blend strength (0..1)
    exp_horizon: vec4<f32>,
    // Visual Lab (#201): rgb = linear sun halo tint, a = pad
    exp_sun_color: vec4<f32>,
};

const SKY_FLAG_FARBOX: u32 = 1u << 0u;
const SKY_FLAG_PORTAL: u32 = 1u << 1u;
const SKY_FLAG_FAST: u32 = 1u << 2u;
const SKY_FLAG_FOG: u32 = 1u << 3u;
const SKY_FLAG_EXP_ATMOSPHERE: u32 = 1u << 4u;

const Q3_LAYER_ACTIVE: u32 = 1u << 0u;

const TAU: f32 = 6.28318530718;
const CLOUD_RADIUS: f32 = 4096.0;
const SKY_FOG_BOX: f32 = 5.0;

@group(constants::MATERIAL_BIND_GROUP) @binding(0)
var<uniform> sky: SkyUniform;
@group(constants::MATERIAL_BIND_GROUP) @binding(1)
var sky_farbox_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(2)
var sky_farbox_sampler: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(3)
var sky_layer0_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(4)
var sky_layer0_sampler: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(5)
var sky_layer1_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(6)
var sky_layer1_sampler: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(7)
var sky_layer2_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(8)
var sky_layer2_sampler: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(9)
var sky_portal_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(10)
var sky_portal_sampler: sampler;

fn sky_bevy_to_et(v: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(v.x, -v.z, v.y);
}

fn sky_side_st(d: vec3<f32>) -> vec3<f32> {
    let a = abs(d);
    if a.x >= a.y && a.x >= a.z {
        if d.x > 0.0 {
            return vec3<f32>(0.0, -d.y / a.x, d.z / a.x);
        }
        return vec3<f32>(1.0, d.y / a.x, d.z / a.x);
    }
    if a.y >= a.z {
        if d.y > 0.0 {
            return vec3<f32>(2.0, d.x / a.y, d.z / a.y);
        }
        return vec3<f32>(3.0, -d.x / a.y, d.z / a.y);
    }
    if d.z < 0.0 {
        return vec3<f32>(5.0, -d.y / a.z, d.x / a.z);
    }
    return vec3<f32>(4.0, -d.y / a.z, -d.x / a.z);
}

fn sky_farbox_uv(side_st: vec3<f32>, inset: f32) -> vec2<f32> {
    let side = u32(side_st.x + 0.5);
    var image = side;
    if side == 1u {
        image = 2u;
    } else if side == 2u {
        image = 1u;
    }
    let uv = clamp(
        vec2<f32>((side_st.y + 1.0) * 0.5, 1.0 - (side_st.z + 1.0) * 0.5),
        vec2<f32>(inset),
        vec2<f32>(1.0 - inset),
    );
    let col = f32(image % 3u);
    let row = f32((image / 3u) % 2u);
    return vec2<f32>((col + uv.x) / 3.0, (row + uv.y) / 2.0);
}

fn sky_cloud_tc(d: vec3<f32>, cloud_height: f32) -> vec2<f32> {
    let r = CLOUD_RADIUS;
    let h = max(cloud_height, 1.0);
    let dd = max(dot(d, d), 1e-8);
    let disc = d.z * d.z * r * r + dd * (2.0 * r * h + h * h);
    let p = (-2.0 * d.z * r + 2.0 * sqrt(max(disc, 0.0))) / (2.0 * dd);
    let v = normalize(d * p + vec3<f32>(0.0, 0.0, r));
    return vec2<f32>(acos(clamp(v.x, -1.0, 1.0)), acos(clamp(v.y, -1.0, 1.0)));
}

fn sky_layer_uv(layer: SkyLayer, base: vec2<f32>, time_sec: f32) -> vec2<f32> {
    var uv = vec2<f32>(dot(layer.tc_matrix.xy, base), dot(layer.tc_matrix.zw, base))
        + layer.tc_offset.xy;
    let angle = layer.tc_anim.x * time_sec;
    if abs(angle) > 1e-6 {
        let c = cos(angle);
        let s = sin(angle);
        let centered = uv - vec2<f32>(0.5, 0.5);
        uv = vec2<f32>(centered.x * c - centered.y * s, centered.x * s + centered.y * c)
            + vec2<f32>(0.5, 0.5);
    }
    uv += layer.tc_offset.zw * time_sec;
    if abs(layer.tc_anim.y) > 1e-6 {
        let now = (layer.tc_anim.w + time_sec * layer.tc_anim.z) * TAU;
        uv.x += sin((uv.y * 2.0) * TAU + now) * layer.tc_anim.y;
        uv.y += sin((uv.x * 2.0) * TAU + now * 1.13) * layer.tc_anim.y;
    }
    return uv;
}

fn sky_blend_factor(code: u32, src: vec4<f32>, dst: vec4<f32>) -> vec4<f32> {
    switch code {
        case 0u: { return vec4<f32>(0.0); }
        case 1u: { return vec4<f32>(1.0); }
        case 2u: { return src; }
        case 3u: { return vec4<f32>(1.0) - src; }
        case 4u: { return dst; }
        case 5u: { return vec4<f32>(1.0) - dst; }
        case 6u: { return vec4<f32>(src.a); }
        case 7u: { return vec4<f32>(1.0 - src.a); }
        case 8u: { return vec4<f32>(dst.a); }
        case 9u: { return vec4<f32>(1.0 - dst.a); }
        case 10u: {
            let f = min(src.a, 1.0 - dst.a);
            return vec4<f32>(f, f, f, 1.0);
        }
        default: { return vec4<f32>(1.0); }
    }
}

fn sky_apply_layer(layer: SkyLayer, texel: vec4<f32>, dst: vec4<f32>) -> vec4<f32> {
    if (layer.modes.z & Q3_LAYER_ACTIVE) == 0u {
        return dst;
    }
    let src = texel * layer.color;
    let fs = sky_blend_factor(layer.modes.x, src, dst);
    let fd = sky_blend_factor(layer.modes.y, src, dst);
    return clamp(src * fs + dst * fd, vec4<f32>(0.0), vec4<f32>(1.0));
}

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    var color = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    if (sky.flags & SKY_FLAG_PORTAL) != 0u {
        let screen_uv = in.position.xy / max(view.viewport.zw, vec2<f32>(1.0));
        let portal = textureSampleLevel(sky_portal_texture, sky_portal_sampler, screen_uv, 0.0);
        color = vec4<f32>(portal.rgb, 1.0);
    } else if (sky.flags & SKY_FLAG_FAST) != 0u {
        color = vec4<f32>(sky.fog.rgb, 1.0);
    } else {
        let time_sec = select(globals.time, sky.params.x, sky.params.x >= 0.0);
        let dir = normalize(sky_bevy_to_et(in.world_position.xyz - view.world_position));
        let side_st = sky_side_st(dir);

        if (sky.flags & SKY_FLAG_FARBOX) != 0u {
            let farbox = textureSampleLevel(
                sky_farbox_texture,
                sky_farbox_sampler,
                sky_farbox_uv(side_st, sky.params.z),
                0.0,
            );
            color = vec4<f32>(farbox.rgb, 1.0);
        }

        let any_cloud_layer = ((sky.layers[0].modes.z | sky.layers[1].modes.z | sky.layers[2].modes.z)
            & Q3_LAYER_ACTIVE) != 0u;
        if sky.params.w > 0.5 && any_cloud_layer {
            // The cloud dome never covers the bottom face (`side == 5`). Texture coordinates
            // and their screen derivatives are evaluated in uniform control flow; the
            // explicit-gradient samples (identical filtering to `textureSample`) then only run
            // where clouds are drawn (#213).
            let draw_clouds = u32(side_st.x + 0.5) != 5u;
            let cloud = sky_cloud_tc(dir, sky.params.y);
            if (sky.layers[0].modes.z & Q3_LAYER_ACTIVE) != 0u {
                let uv0 = sky_layer_uv(sky.layers[0], cloud, time_sec);
                let ddx0 = dpdx(uv0);
                let ddy0 = dpdy(uv0);
                if draw_clouds {
                    let t0 = textureSampleGrad(
                        sky_layer0_texture,
                        sky_layer0_sampler,
                        uv0,
                        ddx0,
                        ddy0,
                    );
                    color = sky_apply_layer(sky.layers[0], t0, color);
                }
            }
            if (sky.layers[1].modes.z & Q3_LAYER_ACTIVE) != 0u {
                let uv1 = sky_layer_uv(sky.layers[1], cloud, time_sec);
                let ddx1 = dpdx(uv1);
                let ddy1 = dpdy(uv1);
                if draw_clouds {
                    let t1 = textureSampleGrad(
                        sky_layer1_texture,
                        sky_layer1_sampler,
                        uv1,
                        ddx1,
                        ddy1,
                    );
                    color = sky_apply_layer(sky.layers[1], t1, color);
                }
            }
            if (sky.layers[2].modes.z & Q3_LAYER_ACTIVE) != 0u {
                let uv2 = sky_layer_uv(sky.layers[2], cloud, time_sec);
                let ddx2 = dpdx(uv2);
                let ddy2 = dpdy(uv2);
                if draw_clouds {
                    let t2 = textureSampleGrad(
                        sky_layer2_texture,
                        sky_layer2_sampler,
                        uv2,
                        ddx2,
                        ddy2,
                    );
                    color = sky_apply_layer(sky.layers[2], t2, color);
                }
            }
        }

        if (sky.flags & SKY_FLAG_FOG) != 0u {
            let a = abs(dir);
            let z = SKY_FOG_BOX / max(max(a.x, a.y), max(a.z, 1e-4));
            let f = clamp(1.0 - exp(-min(sky.fog.a, 1.0) * z), 0.0, 1.0);
            color = vec4<f32>(mix(color.rgb, sky.fog.rgb, f), 1.0);
        }

        // #201 Opt-in Visual Lab sky-to-fog horizon blending & q3map_sun halo.
        if (sky.flags & SKY_FLAG_EXP_ATMOSPHERE) != 0u {
            let horizon_band = pow(1.0 - clamp(abs(dir.z) / 0.34, 0.0, 1.0), 2.2) * sky.exp_horizon.a;
            color = vec4<f32>(mix(color.rgb, sky.exp_horizon.rgb, clamp(horizon_band, 0.0, 0.85)), 1.0);

            if sky.exp_sun.w > 0.001 {
                let sun_dot = max(dot(dir, normalize(sky.exp_sun.xyz)), 0.0);
                let mie_halo = pow(sun_dot, 22.0) * 0.24 + pow(sun_dot, 180.0) * 0.65;
                let sun_disk = smoothstep(0.9985, 0.9996, sun_dot) * 1.4;
                let halo = sky.exp_sun_color.rgb * (mie_halo + sun_disk) * sky.exp_sun.w;
                color = vec4<f32>(color.rgb + halo, 1.0);
            }
        }
    }
    color.a = 1.0;

@if(TONEMAP_IN_SHADER) {
    color = tone_mapping(color, view.color_grading);
}
    return color;
}

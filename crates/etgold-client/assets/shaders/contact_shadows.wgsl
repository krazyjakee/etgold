// ETGold Visual Lab (#313, #368) screen-space contact shadows: short depth-prepass raymarch along
// the view-space sun direction (`<= 10` steps) to ground small props, terrain seams, sandbags,
// railings, and character boots where CSM cascade resolution alone cannot resolve tight contact.
//
// Runs on the view target after the main pass and before volumetric fog, TAA, bloom, and
// tonemapping. Uses Bevy's TAA-jittered `View` projection matrices so depth reprojection matches
// `DepthPrepass`, resolves all MSAA depth samples cleanly, fades out on bright HDR emissives,
// skips sky pixels, first-person viewmodel near depths (`< 24` Quake units, both as receiver and
// occluder), and distant geometry (`> 600` Quake units), and rejects thick silhouettes to prevent
// dark halos or self-shadow acne.

import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput;
import bevy_render::view::View;

struct ContactShadowsUniform {
    // xyz = normalized sun direction (toward sun) in camera view space, w = shadow strength.
    sun_dir_view_and_strength: vec4<f32>,
    // x = base ray length, y = thickness, z = max distance, w = viewmodel near depth cutoff.
    ray_params: vec4<f32>,
    // x = base depth bias, y = step count (<= 10), z/w = reserved.
    bias_and_steps: vec4<f32>,
    clip_from_view: mat4x4<f32>,
    view_from_clip: mat4x4<f32>,
};

struct ReceiverDepth {
    depth: f32,
    coverage: f32,
};

@group(0) @binding(0) var screen_texture: texture_2d<f32>;
@group(0) @binding(1) var screen_sampler: sampler;
@if(MULTISAMPLED) @group(0) @binding(2) var depth_texture: texture_depth_multisampled_2d;
@if(!MULTISAMPLED) @group(0) @binding(2) var depth_texture: texture_depth_2d;
@group(0) @binding(3) var<uniform> settings: ContactShadowsUniform;
@group(0) @binding(4) var<uniform> view: View;

fn load_receiver_depth(coord: vec2<i32>) -> ReceiverDepth {
    @if(MULTISAMPLED) {
        let sample_count = i32(textureNumSamples(depth_texture));
        var max_depth: f32 = 0.0;
        var covered: i32 = 0;
        for (var s: i32 = 0; s < sample_count; s = s + 1) {
            let d = textureLoad(depth_texture, coord, s);
            if d > 1e-6 {
                covered = covered + 1;
                max_depth = max(max_depth, d);
            }
        }
        return ReceiverDepth(max_depth, f32(covered) / max(f32(sample_count), 1.0));
    } @else {
        let d = textureLoad(depth_texture, coord, 0);
        return ReceiverDepth(d, select(0.0, 1.0, d > 1e-6));
    }
}

fn load_occluder_depth(coord: vec2<i32>) -> f32 {
    // Sample 0 only for raymarch occluder taps: avoids 4x MSAA depth loads per step while
    // `load_receiver_depth` still resolves all MSAA samples at the origin pixel for clean edges.
    return textureLoad(depth_texture, coord, 0);
}

fn view_pos_from_uv_depth(uv: vec2<f32>, depth: f32) -> vec3<f32> {
    let ndc = vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, depth, 1.0);
    let view_h = view.view_from_clip * ndc;
    return view_h.xyz / max(view_h.w, 1e-6);
}

@fragment
fn fragment(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let src = textureSample(screen_texture, screen_sampler, in.uv);
    let strength = settings.sun_dir_view_and_strength.w;
    if strength <= 0.001 {
        return src;
    }

    // Attenuate smoothly to 0 on bright HDR emissive pixels (flames, lights, glows).
    let max_c = max(src.r, max(src.g, src.b));
    let emissive_fade = 1.0 - smoothstep(1.0, 2.5, max_c);
    if emissive_fade <= 0.001 {
        return src;
    }

    let depth_dims = vec2<i32>(textureDimensions(depth_texture));
    let max_coord = max(depth_dims - vec2<i32>(1), vec2<i32>(0));
    let frag_coord = clamp(vec2<i32>(in.position.xy), vec2<i32>(0), max_coord);
    let receiver = load_receiver_depth(frag_coord);
    let depth = receiver.depth;
    // Reverse-Z: 0.0 is sky / far infinity.
    if depth <= 1e-6 || receiver.coverage <= 0.001 {
        return src;
    }

    let view_pos = view_pos_from_uv_depth(in.uv, depth);
    let linear_depth = -view_pos.z;
    let max_dist = settings.ray_params.z;
    let vm_near = settings.ray_params.w;
    // Exclude depth-compressed first-person viewmodel and distant world geometry.
    if linear_depth <= vm_near || linear_depth >= max_dist {
        return src;
    }

    let near_plane = view.clip_from_view[3][2];
    let sun_dir = settings.sun_dir_view_and_strength.xyz;
    let steps = clamp(i32(settings.bias_and_steps.y), 1, 10);

    let dist_ratio = clamp(linear_depth / max_dist, 0.0, 1.0);
    let ray_len = settings.ray_params.x * mix(0.65, 1.35, dist_ratio);
    let inv_steps = 1.0 / f32(steps);

    // Interleaved gradient noise breaks up step banding without temporal flicker.
    let ign = fract(52.9829189 * fract(dot(in.position.xy, vec2<f32>(0.06711056, 0.00583715))));
    let jitter = 0.35 + 0.65 * ign;

    let depth_bias = settings.bias_and_steps.x + linear_depth * 0.003;
    let thickness = settings.ray_params.y + linear_depth * 0.015;
    let depth_dims_f = vec2<f32>(depth_dims);

    // Project ray origin and displacement to clip space once before marching so each step is a
    // linear interpolation in clip space instead of a full mat4x4 multiply.
    let clip_start = view.clip_from_view * vec4<f32>(view_pos, 1.0);
    let clip_delta = view.clip_from_view * vec4<f32>(sun_dir * ray_len, 0.0);
    let view_z_delta = sun_dir.z * ray_len;

    var occlusion: f32 = 0.0;
    for (var i: i32 = 0; i < steps; i = i + 1) {
        let frac = (f32(i) + jitter) * inv_steps;
        let sample_view_z = view_pos.z + view_z_delta * frac;
        // Stop if the ray crosses behind the camera near plane.
        if sample_view_z >= -0.5 {
            break;
        }
        let clip = clip_start + clip_delta * frac;
        if clip.w <= 1e-5 {
            break;
        }
        let ndc_xy = clip.xy / clip.w;
        let sample_uv = vec2<f32>(ndc_xy.x * 0.5 + 0.5, 0.5 - ndc_xy.y * 0.5);
        if sample_uv.x <= 0.0 || sample_uv.x >= 1.0 || sample_uv.y <= 0.0 || sample_uv.y >= 1.0 {
            break;
        }

        let sample_px = clamp(vec2<i32>(sample_uv * depth_dims_f), vec2<i32>(0), max_coord);
        let scene_depth = load_occluder_depth(sample_px);
        if scene_depth <= 1e-6 {
            continue;
        }
        let scene_linear = near_plane / max(scene_depth, 1e-6);
        // Never allow the depth-compressed first-person viewmodel to cast screen-space shadows.
        if scene_linear <= vm_near {
            continue;
        }

        let ray_linear = -sample_view_z;
        let delta = ray_linear - scene_linear;
        if delta > depth_bias && delta < thickness {
            let thick_fade = 1.0 - smoothstep(thickness * 0.55, thickness, delta);
            let step_fade = 1.0 - f32(i) / f32(steps);
            let edge_dist = min(
                min(sample_uv.x, 1.0 - sample_uv.x),
                min(sample_uv.y, 1.0 - sample_uv.y),
            );
            let edge_fade = smoothstep(0.0, 0.06, edge_dist);
            let hit = thick_fade * mix(0.45, 1.0, step_fade) * edge_fade;
            occlusion = max(occlusion, hit);
            if occlusion >= 0.98 {
                break;
            }
        }
    }

    let dist_fade = 1.0 - smoothstep(max_dist * 0.65, max_dist, linear_depth);
    let near_fade = smoothstep(vm_near, vm_near + 8.0, linear_depth);
    let frag_edge = min(min(in.uv.x, 1.0 - in.uv.x), min(in.uv.y, 1.0 - in.uv.y));
    let frag_edge_fade = smoothstep(0.0, 0.04, frag_edge);

    // Cap attenuation at 0.45 so contact shadows ground props subtly without crushing blacks.
    let shadow = clamp(
        occlusion * strength * dist_fade * near_fade * frag_edge_fade * emissive_fade
            * receiver.coverage,
        0.0,
        0.45,
    );
    return vec4<f32>(src.rgb * (1.0 - shadow), src.a);
}

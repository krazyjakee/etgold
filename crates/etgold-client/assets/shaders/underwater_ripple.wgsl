// ETGold Visual Lab (#196) underwater lens ripple: a subtle screen-space refraction post-process
// with a faint caustic shimmer, drawn while the main camera is submerged (`CONTENTS_WATER`) and
// `r_expUnderwaterFx 1`. Runs after tonemapping on the view target (fullscreen triangle).
//
// The UV offset is two travelling sine fields, aspect-corrected and weighted towards the screen
// edges so the crosshair area stays steady for aiming; the amplitude is a few pixels at most.

import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput;

struct UnderwaterRipple {
    // UV-space refraction amplitude.
    strength: f32,
    // Animation time (s).
    time: f32,
    // Caustic shimmer amount.
    caustic: f32,
    _pad: f32,
    // rgb = linear waterfogvars tint, a = tint mix.
    tint: vec4<f32>,
};

@group(0) @binding(0) var screen_texture: texture_2d<f32>;
@group(0) @binding(1) var screen_sampler: sampler;
@group(0) @binding(2) var<uniform> ripple: UnderwaterRipple;

@fragment
fn fragment(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let uv = in.uv;
    let t = ripple.time;
    let dims = vec2<f32>(textureDimensions(screen_texture));
    let p = vec2<f32>(uv.x * dims.x / max(dims.y, 1.0), uv.y);

    let w1 = sin(p.y * 38.0 + t * 2.1) + sin((p.x + p.y) * 23.0 - t * 1.6);
    let w2 = cos(p.x * 31.0 - t * 1.8) + sin((p.x - p.y) * 27.0 + t * 1.3);
    // 0.35 at the centre -> 1.0 towards the edges.
    let edge = mix(0.35, 1.0, smoothstep(0.1, 0.9, length(uv - vec2<f32>(0.5)) * 2.0));
    let offset = vec2<f32>(w1, w2) * (0.5 * ripple.strength * edge);
    let suv = clamp(uv + offset, vec2<f32>(0.0005), vec2<f32>(0.9995));

    var color = textureSample(screen_texture, screen_sampler, suv);
    // Caustic shimmer where the two fields interfere constructively (soft bright bands).
    let c = pow(clamp(0.5 + 0.125 * (w1 * w2), 0.0, 1.0), 6.0) * ripple.caustic;
    let lit = color.rgb * (1.0 + c) + ripple.tint.rgb * (c * 0.5);
    let tinted = mix(lit, lit * (0.6 + ripple.tint.rgb), ripple.tint.a);
    return vec4<f32>(tinted, color.a);
}

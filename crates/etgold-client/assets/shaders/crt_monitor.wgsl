// ETGold Visual Lab CRT monitor post-process shader (ported from ninja-master `crt.frag`).
// Runs on the main 3D view target after tonemapping, AA, and CAS sharpening (before upscaling),
// operating in Bevy's native linear-light ViewTarget color space.
//
// Features:
// - Inverse barrel curvature bending the image and rounded glass bezel together
// - Soft analogue horizontal phosphor beam & bright-area linear-light bloom halo
// - Luminance-widened 3-lobe Gaussian scanlines with anti-alias fade in small viewports
// - Physical-pixel RGB aperture grille with resolution-aware fade
// - Subtle glass edge vignette and anti-aliased bezel falloff

import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput;

struct CrtMonitor {
    // Barrel distortion strength (`0.0..=0.18`; 0.045 = 25% default subtle curve).
    curvature: f32,
    // Scanline beam narrowing (`0.0..=1.0`; 0 = wide subtle beams, 1 = dark crisp scanlines).
    scanlines: f32,
    // Virtual CRT vertical scanline count (e.g. 360.0 divides 720p/1080p/1440p/4K cleanly).
    beam_lines: f32,
    _pad: f32,
};

@group(0) @binding(0) var screen_texture: texture_2d<f32>;
@group(0) @binding(1) var screen_sampler: sampler;
@group(0) @binding(2) var<uniform> crt: CrtMonitor;

fn light(uv: vec2<f32>, source_size: vec2<f32>) -> vec3<f32> {
    let half_texel = vec2<f32>(0.5) / source_size;
    let clamped = clamp(uv, half_texel, vec2<f32>(1.0) - half_texel);
    // Bevy's ViewTarget is already linear light (Rgba16Float HDR or hardware-decoded sRGB).
    return max(textureSampleLevel(screen_texture, screen_sampler, clamped, 0.0).rgb, vec3<f32>(0.0));
}

@fragment
fn fragment(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let source_size = max(vec2<f32>(textureDimensions(screen_texture)), vec2<f32>(1.0));
    let viewport_size = source_size;
    let beam_y = max(crt.beam_lines, 1.0);
    let beam_size = vec2<f32>(beam_y * (viewport_size.x / viewport_size.y), beam_y);

    // Inverse barrel mapping bends the picture and the glass edges together.
    var p = in.uv * 2.0 - vec2<f32>(1.0);
    p = p * (vec2<f32>(1.0) + crt.curvature * p.yx * p.yx);
    let uv = p * 0.5 + vec2<f32>(0.5);

    let corner = abs(p) - vec2<f32>(0.965);
    let glass = length(max(corner, vec2<f32>(0.0))) + min(max(corner.x, corner.y), 0.0) - 0.035;
    let min_dim = max(min(viewport_size.x, viewport_size.y), 1.0);
    let edge = 1.0 - smoothstep(-2.0 / min_dim, 0.0, glass);
    if edge <= 0.0 {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }

    // A slightly soft analogue beam, blended in linear light.
    let dx = vec2<f32>(0.55 / beam_size.x, 0.0);
    var color = light(uv, source_size) * 0.64
        + (light(uv - dx, source_size) + light(uv + dx, source_size)) * 0.18;
    let dy = vec2<f32>(0.0, 1.0 / beam_size.y);
    let halo = light(uv - dx * 2.5, source_size)
        + light(uv + dx * 2.5, source_size)
        + light(uv - dy, source_size)
        + light(uv + dy, source_size);
    color = color + max(halo * 0.25 - vec3<f32>(0.25), vec3<f32>(0.0)) * 0.10;

    // Brighter phosphors produce wider beams. Fade unresolved lines away in
    // small windows instead of letting them alias into large dark bands.
    let luminance = dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
    let width = 0.50 + 0.08 * sqrt(max(luminance, 0.0)) - 0.14 * crt.scanlines;
    let inv_w2 = 1.0 / (width * width);
    let d = fract(uv.y * beam_size.y) - 0.5;
    let d_minus = d - 1.0;
    let d_plus = d + 1.0;
    var beam = exp(-d * d * inv_w2)
        + exp(-d_minus * d_minus * inv_w2)
        + exp(-d_plus * d_plus * inv_w2);
    beam = beam / (1.0 + 2.0 * exp(-inv_w2));
    color = color * mix(1.0, beam, smoothstep(1.0, 2.0, viewport_size.y / beam_size.y));

    // RGB aperture grille in physical output pixels, stable across resizing.
    let stripe = u32(floor(max(in.position.x, 0.0))) % 3u;
    var mask = vec3<f32>(0.82);
    if stripe == 0u {
        mask.r = 1.0;
    } else if stripe == 1u {
        mask.g = 1.0;
    } else {
        mask.b = 1.0;
    }
    let mask_visibility = smoothstep(1.5, 3.0, viewport_size.x / beam_size.x);
    color = color * mix(vec3<f32>(1.0), mask * 1.10, mask_visibility);

    // Subtle glass corner vignette + anti-aliased bezel falloff in linear space.
    color = color * (1.0 - 0.10 * dot(p * p, vec2<f32>(0.5)));
    let edge_linear = pow(clamp(edge, 0.0, 1.0), 2.2);
    return vec4<f32>(max(color, vec3<f32>(0.0)) * edge_linear, 1.0);
}

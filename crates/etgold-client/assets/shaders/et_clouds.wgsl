// ETGold main-menu `ui/assets/et_clouds` backdrop (#210, #373): `bevy_ui` `UiMaterial` fragment
// shader replacing the former 30 Hz CPU compositor. Executes `scripts/ui_assets.shader ::
// ui/assets/et_clouds` over the `background_1` parchment tan (`.70 .63 .49`) at full frame rate:
//
// 1. `wurzburg_clouds` (`tcMod scale 0.65 0.75`, `tcMod scroll 0.0025 -0.002`), opaque base stage
// 2. `wurzburg_clouds` (`blendFunc GL_DST_COLOR GL_ONE`, `tcMod scale 1.35 0.96`, `scroll 0.055 -0.04`)
// 3. `ydnar_lightning` (`blendFunc GL_SRC_ALPHA GL_ONE`, `tcMod scale 1.275 -1.2`, `scroll 0.0025 -0.002`)
// 4. `ydnar_lightning` (`blendFunc GL_SRC_ALPHA GL_ONE`, `tcMod scale 1 0.85`, `scroll 0.0025 0.002`)
// 5. `clampmap background_mask` (`blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA`, `tcMod stretch`)
//
// The `rgbGen` / `alphaGen` waves (including the `noise` wave), the `tcMod stretch` scale and the
// wrapped scroll offsets are evaluated on the CPU (`EtCloudsUniform::at`) and uploaded as a
// uniform. Source textures are uploaded as non-sRGB `Rgba8Unorm` with hardware linear filtering
// (`Repeat` for clouds/lightning, `ClampToEdge` for the mask) so `textureSample` filters and
// blends directly in sRGB-encoded space like the original RGBA8 framebuffer, leaving only a single
// `srgb_decode` at output.

struct EtCloudsParams {
    // xy = stage 1 scroll, zw = stage 2 scroll (wrapped to [0, 1)).
    clouds_scroll: vec4<f32>,
    // xy = stage 3 scroll, zw = stage 4 scroll (wrapped to [0, 1)).
    lightning_scroll: vec4<f32>,
    // x = stage 3 weight, y = stage 4 weight, z = mask inverse stretch, w = time (s).
    waves: vec4<f32>,
    // x = `ET_CLOUDS_FLAG_*`.
    flags: vec4<u32>,
};

@group(1) @binding(0)
var<uniform> params: EtCloudsParams;
@group(1) @binding(1)
var clouds_tex: texture_2d<f32>;
@group(1) @binding(2)
var clouds_sampler: sampler;
@group(1) @binding(3)
var lightning_tex: texture_2d<f32>;
@group(1) @binding(4)
var lightning_sampler: sampler;
@group(1) @binding(5)
var mask_tex: texture_2d<f32>;
@group(1) @binding(6)
var mask_sampler: sampler;

const FLAG_CLOUDS: u32 = 1u;
const FLAG_LIGHTNING: u32 = 2u;
const FLAG_MASK: u32 = 4u;

const TAN: vec3<f32> = vec3<f32>(0.70, 0.63, 0.49);
const MIN_WAVE: f32 = 0.001;

// sRGB-encoded -> linear for Bevy's UI render target.
fn srgb_decode(s: vec3<f32>) -> vec3<f32> {
    let c = clamp(s, vec3<f32>(0.0), vec3<f32>(1.0));
    let lo = c / 12.92;
    let hi = pow((c + 0.055) / 1.055, vec3<f32>(2.4));
    return select(hi, lo, c <= vec3<f32>(0.04045));
}

@fragment
fn fragment(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let u = uv.x;
    let v = uv.y;
    let flags = params.flags.x;
    var rgb = TAN;

    if (flags & FLAG_CLOUDS) != 0u {
        let cs = params.clouds_scroll;
        let c0 = textureSample(
            clouds_tex,
            clouds_sampler,
            vec2<f32>(u * 0.65 + cs.x, v * 0.75 + cs.y),
        ).rgb;
        // Stage 1 in `scripts/ui_assets.shader :: ui/assets/et_clouds` has no blendFunc
        // (opaque replace), preserving the cool stormy charcoal sky rather than tinting tan.
        rgb = c0;
        let c1 = textureSample(
            clouds_tex,
            clouds_sampler,
            vec2<f32>(u * 1.35 + cs.z, v * 0.96 + cs.w),
        ).rgb;
        rgb = min(rgb * (vec3<f32>(1.0) + c1), vec3<f32>(1.0));
    }

    if (flags & FLAG_LIGHTNING) != 0u {
        let ls = params.lightning_scroll;
        if params.waves.x > MIN_WAVE {
            let c2 = textureSample(
                lightning_tex,
                lightning_sampler,
                vec2<f32>(u * 1.275 + ls.x, v * -1.2 + ls.y),
            );
            rgb = min(rgb + c2.rgb * (c2.a * params.waves.x), vec3<f32>(1.0));
        }
        if params.waves.y > MIN_WAVE {
            let c3 = textureSample(
                lightning_tex,
                lightning_sampler,
                vec2<f32>(u + ls.z, v * 0.85 + ls.w),
            );
            rgb = min(rgb + c3.rgb * (c3.a * params.waves.y), vec3<f32>(1.0));
        }
    }

    if (flags & FLAG_MASK) != 0u {
        let s = params.waves.z;
        let m = textureSample(
            mask_tex,
            mask_sampler,
            vec2<f32>((u - 0.5) * s + 0.5, (v - 0.5) * s + 0.5),
        );
        rgb = m.rgb * m.a + rgb * (1.0 - m.a);
    }

    return vec4<f32>(srgb_decode(rgb), 1.0);
}

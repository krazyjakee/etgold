// ETGold main-menu `ui/assets/et_clouds` backdrop (#210): `bevy_ui` `UiMaterial` fragment shader
// replacing the former 30 Hz CPU compositor. Executes `scripts/ui_assets.shader ::
// ui/assets/et_clouds` over the `background_1` parchment tan (`.70 .63 .49`) at full frame rate:
//
// 1. `wurzburg_clouds` (`tcMod scale 0.65 0.75`, `tcMod scroll 0.0025 -0.002`), 85% over the tan
// 2. `wurzburg_clouds` (`blendFunc GL_DST_COLOR GL_ONE`, `tcMod scale 1.35 0.96`, `scroll 0.055 -0.04`)
// 3. `ydnar_lightning` (`blendFunc GL_SRC_ALPHA GL_ONE`, `tcMod scale 1.275 -1.2`, `scroll 0.0025 -0.002`)
// 4. `ydnar_lightning` (`blendFunc GL_SRC_ALPHA GL_ONE`, `tcMod scale 1 0.85`, `scroll 0.0025 0.002`)
// 5. `clampmap background_mask` (`blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA`, `tcMod stretch`)
//
// The `rgbGen` / `alphaGen` waves (including the `noise` wave), the `tcMod stretch` scale and the
// wrapped scroll offsets are evaluated on the CPU (`EtCloudsUniform::at`) and uploaded as a
// uniform. Texels are fetched with `textureLoad` and filtered by hand so the bilinear footprint
// matches the CPU reference exactly (repeat for the clouds / lightning, clamp for the mask), and
// the stages blend in sRGB-encoded space like the original RGBA8 framebuffer.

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
var lightning_tex: texture_2d<f32>;
@group(1) @binding(3)
var mask_tex: texture_2d<f32>;

const FLAG_CLOUDS: u32 = 1u;
const FLAG_LIGHTNING: u32 = 2u;
const FLAG_MASK: u32 = 4u;

const TAN: vec3<f32> = vec3<f32>(0.70, 0.63, 0.49);
const CLOUD_OPACITY: f32 = 0.85;
const MIN_WAVE: f32 = 0.001;

// Linear -> sRGB-encoded (undoes the `Rgba8UnormSrgb` decode of the UI images).
fn srgb_encode(l: vec3<f32>) -> vec3<f32> {
    let c = clamp(l, vec3<f32>(0.0), vec3<f32>(1.0));
    let lo = c * 12.92;
    let hi = 1.055 * pow(c, vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}

// sRGB-encoded -> linear (the former composite was stored in an `Rgba8UnormSrgb` texture).
fn srgb_decode(s: vec3<f32>) -> vec3<f32> {
    let c = clamp(s, vec3<f32>(0.0), vec3<f32>(1.0));
    let lo = c / 12.92;
    let hi = pow((c + 0.055) / 1.055, vec3<f32>(2.4));
    return select(hi, lo, c <= vec3<f32>(0.04045));
}

fn texel(tex: texture_2d<f32>, x: i32, y: i32) -> vec4<f32> {
    let c = textureLoad(tex, vec2<i32>(x, y), 0);
    return vec4<f32>(srgb_encode(c.rgb), c.a);
}

// Repeating bilinear sample: texel `floor(fract(uv) * size)` blended with its +1 neighbour.
fn sample_repeat(tex: texture_2d<f32>, u: f32, v: f32) -> vec4<f32> {
    let dims = vec2<i32>(textureDimensions(tex));
    let fx = fract(u) * f32(dims.x);
    let fy = fract(v) * f32(dims.y);
    let xi = i32(floor(fx));
    let yi = i32(floor(fy));
    let tx = fx - f32(xi);
    let ty = fy - f32(yi);
    let x0 = xi % dims.x;
    let x1 = (x0 + 1) % dims.x;
    let y0 = yi % dims.y;
    let y1 = (y0 + 1) % dims.y;
    let top = mix(texel(tex, x0, y0), texel(tex, x1, y0), tx);
    let bottom = mix(texel(tex, x0, y1), texel(tex, x1, y1), tx);
    return mix(top, bottom, ty);
}

// Clamped bilinear sample over `[0, size - 1]` texel coordinates.
fn sample_clamp(tex: texture_2d<f32>, u: f32, v: f32) -> vec4<f32> {
    let dims = vec2<i32>(textureDimensions(tex));
    let max_x = f32(dims.x - 1);
    let max_y = f32(dims.y - 1);
    let fx = clamp(u * max_x, 0.0, max_x);
    let fy = clamp(v, 0.0, 1.0) * max_y;
    let x0 = min(i32(fx), dims.x - 1);
    let y0 = min(i32(fy), dims.y - 1);
    let x1 = min(x0 + 1, dims.x - 1);
    let y1 = min(y0 + 1, dims.y - 1);
    let tx = fx - f32(x0);
    let ty = fy - f32(y0);
    let top = mix(texel(tex, x0, y0), texel(tex, x1, y0), tx);
    let bottom = mix(texel(tex, x0, y1), texel(tex, x1, y1), tx);
    return mix(top, bottom, ty);
}

@fragment
fn fragment(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let u = uv.x;
    let v = uv.y;
    let flags = params.flags.x;
    var rgb = TAN;

    if (flags & FLAG_CLOUDS) != 0u {
        let cs = params.clouds_scroll;
        let c0 = sample_repeat(clouds_tex, u * 0.65 + cs.x, v * 0.75 + cs.y).rgb;
        rgb = c0 * CLOUD_OPACITY + TAN * (1.0 - CLOUD_OPACITY);
        let c1 = sample_repeat(clouds_tex, u * 1.35 + cs.z, v * 0.96 + cs.w).rgb;
        rgb = min(rgb * (vec3<f32>(1.0) + c1), vec3<f32>(1.0));
    }

    if (flags & FLAG_LIGHTNING) != 0u {
        let ls = params.lightning_scroll;
        if params.waves.x > MIN_WAVE {
            let c2 = sample_repeat(lightning_tex, u * 1.275 + ls.x, v * -1.2 + ls.y);
            rgb = min(rgb + c2.rgb * (c2.a * params.waves.x), vec3<f32>(1.0));
        }
        if params.waves.y > MIN_WAVE {
            let c3 = sample_repeat(lightning_tex, u + ls.z, v * 0.85 + ls.w);
            rgb = min(rgb + c3.rgb * (c3.a * params.waves.y), vec3<f32>(1.0));
        }
    }

    if (flags & FLAG_MASK) != 0u {
        let s = params.waves.z;
        let m = sample_clamp(mask_tex, (u - 0.5) * s + 0.5, (v - 0.5) * s + 0.5);
        rgb = m.rgb * m.a + rgb * (1.0 - m.a);
    }

    return vec4<f32>(srgb_decode(rgb), 1.0);
}

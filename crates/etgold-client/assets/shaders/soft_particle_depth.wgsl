// ETGold Visual Lab (#200, #368) soft particles: copies the main camera's prepass depth
// (reverse-Z) into a filterable R16Float target that depth-soft bevy_hanabi effects read in their
// fragment stage. Depth is pre-scaled by SOFT_DEPTH_SCALE (= `soft_particles::SOFT_DEPTH_SCALE`)
// so far surfaces never fall into half-float subnormals. 0 (sky / nothing drawn) means "infinitely
// far". Under MSAA, takes the farthest depth (minimum reverse-Z) across all samples so foreground
// silhouette edges never bleed opaque-edge fade halos onto background particles.

import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput;

@if(MULTISAMPLED) @group(0) @binding(0) var depth_texture: texture_depth_multisampled_2d;
@if(!MULTISAMPLED) @group(0) @binding(0) var depth_texture: texture_depth_2d;

const SOFT_DEPTH_SCALE: f32 = 16384.0;

fn load_resolved_depth(coord: vec2<i32>) -> f32 {
    @if(MULTISAMPLED) {
        let sample_count = i32(textureNumSamples(depth_texture));
        var depth = textureLoad(depth_texture, coord, 0);
        for (var s: i32 = 1; s < sample_count; s = s + 1) {
            depth = min(depth, textureLoad(depth_texture, coord, s));
        }
        return depth;
    } @else {
        return textureLoad(depth_texture, coord, 0);
    }
}

@fragment
fn fragment(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(textureDimensions(depth_texture));
    let max_coord = max(dims - vec2<i32>(1), vec2<i32>(0));
    let coord = clamp(vec2<i32>(in.uv * vec2<f32>(dims)), vec2<i32>(0), max_coord);
    let depth = load_resolved_depth(coord);
    return vec4<f32>(depth * SOFT_DEPTH_SCALE, 0.0, 0.0, 1.0);
}

// ETGold Visual Lab (#200) soft particles: copies the main camera's prepass depth (reverse-Z) into
// a filterable R16Float target that depth-soft bevy_hanabi effects read in their fragment stage.
// Depth is pre-scaled by SOFT_DEPTH_SCALE (= `soft_particles::SOFT_DEPTH_SCALE`) so far surfaces
// never fall into half-float subnormals. 0 (sky / nothing drawn) means "infinitely far".

@if(MULTISAMPLED) @group(0) @binding(0) var depth_texture: texture_depth_multisampled_2d;
@if(!MULTISAMPLED) @group(0) @binding(0) var depth_texture: texture_depth_2d;

const SOFT_DEPTH_SCALE: f32 = 16384.0;

@fragment
fn fragment(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let depth = textureLoad(depth_texture, vec2<i32>(position.xy), 0);
    return vec4<f32>(depth * SOFT_DEPTH_SCALE, 0.0, 0.0, 1.0);
}

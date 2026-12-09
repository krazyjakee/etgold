//! Water surface disturbances: the short-lived expanding ring of cgame `VfxKind::WaterSplash`
//! (bullet and blast impacts on water), and the spreading ripple trains and foam patch left
//! where a player's body broke the surface (`VfxKind::WaterEnter` / `WaterExit`).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use bevy::asset::{RenderAssetUsages, uuid_handle};
use bevy::ecs::system::SystemParam;
use bevy::mesh::{Indices, MeshVertexBufferLayoutRef, PrimitiveTopology};
use bevy::pbr::{MaterialPipeline, MaterialPipelineKey};
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, RenderPipelineDescriptor, ShaderType, SpecializedMeshPipelineError,
};
use bevy::shader::ShaderRef;
use etgold_physics::ClipMap;
use etgold_physics::contents::CONTENTS_WATER;

use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::coords::bevy_to_et_pos;
use crate::render::fog::{GlobalFogState, MapCollision, global_fog_alpha};
use crate::render::multiview::MultiviewCamera;
use crate::render::presets::RenderSettings;
use crate::render::sky::SkyPortalCamera;
use crate::render::visual_lab::{
    CachedEffectiveVisualLab, VisualLabConfig, VisualLabRuntimeAssets,
};
use crate::vfx::particle_lighting::{LitParticleKind, compute_particle_light_tint};

/// Stable handle of the embedded `water_splash.wgsl` shader.
pub const WATER_SPLASH_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001401");

/// Embedded WESL source for [`WaterSplashMaterial`].
pub const WATER_SPLASH_SHADER_SOURCE: &str = include_str!("../../assets/shaders/water_splash.wgsl");

/// Default linear water body absorption tint when the map defines no `waterfogvars`.
const DEFAULT_WATER_BODY_TINT: Vec3 = Vec3::new(0.14, 0.28, 0.34);

/// Number of radial segments on the 3D flaring liquid crown skirt mesh.
const CROWN_SEGMENTS: u32 = 36;
/// Number of vertical rings on the 3D flaring liquid crown skirt mesh.
const CROWN_RINGS: u32 = 6;

/// Number of discrete alpha buckets cached for water splash materials (`0..=SPLASH_ALPHA_STEPS`).
const SPLASH_ALPHA_STEPS: u8 = 32;

/// Segments around the soft ripple / foam meshes.
const SOFT_MESH_SEGMENTS: u32 = 48;

/// `(radius, opacity)` loops of the ripple-train mesh: a strong leading crest at the rim trailed
/// by two weaker ones, each feathered to nothing on both sides. The mesh grows as a whole, so
/// the crests also drift apart as they travel outwards.
const RIPPLE_PROFILE: &[(f32, f32)] = &[
    (0.50, 0.0),
    (0.56, 0.22),
    (0.62, 0.0),
    (0.70, 0.0),
    (0.77, 0.5),
    (0.84, 0.0),
    (0.88, 0.0),
    (0.95, 1.0),
    (1.0, 0.0),
];

/// `(radius, opacity)` loops of the foam-patch mesh: densest in the middle, gone at the rim.
const FOAM_PROFILE: &[(f32, f32)] = &[(0.0, 1.0), (0.4, 0.85), (0.75, 0.35), (1.0, 0.0)];

/// How a splash is drawn on the water surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SplashStyle {
    /// One hard-edged expanding ring (bullet and blast impacts).
    #[default]
    Ring,
    /// Soft train of concentric ripples spreading from where a body broke the surface.
    Ripples,
    /// Soft patch of churned white water left where a body broke the surface.
    Foam,
}

/// 5-bit RGB quantization steps (`0..=31`, max 32 steps per channel) so similar splash tints share
/// cached materials.
const SPLASH_RGB_STEPS: u8 = 31;

/// Material cache size above which unused entries (`Arc::strong_count <= 1`) are pruned.
const SPLASH_MATERIAL_PRUNE_THRESHOLD: usize = 64;

/// Concurrent splash ring cap; spawning past it despawns the oldest ring.
const MAX_WATER_SPLASHES: usize = 96;

/// Request a splash at `pos` (Bevy Y-up space).
#[derive(Message, Debug, Clone, Copy)]
pub struct WaterSplashEvent {
    /// Splash center.
    pub pos: Vec3,
    /// Water surface normal.
    pub normal: Vec3,
    /// Final ring radius (Quake units).
    pub radius: f32,
    /// Lifetime in seconds.
    pub duration_sec: f32,
    /// Linear RGBA tint.
    pub color: [f32; 4],
    /// Shape drawn on the surface.
    pub style: SplashStyle,
    /// Seconds before it appears (staggers successive ripple trains).
    pub delay_sec: f32,
}

/// Active splash ring, ripple train, foam boil, or 3D liquid crown.
#[derive(Component, Debug, Clone)]
pub struct WaterSplash {
    /// Seconds since it appeared; negative while still waiting out its delay.
    age: f32,
    duration: f32,
    radius: f32,
    color: [f32; 4],
    style: SplashStyle,
    last_alpha_bucket: u8,
}

/// Shader rendering mode for [`EnhancedWaterSplash`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnhancedSplashKind {
    /// Dispersive specular concentric wave ripples (`style = 0`).
    Ripples,
    /// Organic lacy churning whitewater foam (`style = 1`).
    Foam,
    /// Short-lived 3D flaring translucent liquid splash crown (`style = 2`).
    Crown,
}

impl EnhancedSplashKind {
    const fn shader_code(self) -> f32 {
        match self {
            Self::Ripples => 0.0,
            Self::Foam => 1.0,
            Self::Crown => 2.0,
        }
    }
}

/// Extra animation metadata for shader-driven `ET Gold` splashes ([`WaterSplashMaterial`]).
#[derive(Component, Debug, Clone, Copy)]
pub struct EnhancedWaterSplash {
    kind: EnhancedSplashKind,
    /// Peak crown height in Quake units (used when `kind == EnhancedSplashKind::Crown`).
    crown_height: f32,
}

/// GPU uniform uploaded by [`WaterSplashMaterial`] (`water_splash.wgsl`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect, ShaderType)]
pub struct WaterSplashUniform {
    /// `x` = normalized age `t` (`0..1`), `y` = shader style code (`0`/`1`/`2`),
    /// `z` = deterministic per-splash seed, `w` = base opacity (`0..1`).
    pub params: Vec4,
    /// `rgb` = locally lit foam/highlight tint (linear), `a` = final world radius (Quake units).
    pub color: Vec4,
    /// `rgb` = linear map water body tint, `a` = sun specular strength (`0..1`).
    pub water_tint: Vec4,
    /// `xyz` = normalized Bevy sun direction (toward sun), `w` = global fog opacity (`0..1`).
    pub sun_dir: Vec4,
    /// `rgb` = linear global fog colour.
    pub fog_color: Vec4,
}

/// Custom shader-driven water splash material (`r_expWaterSplashes`, graduated into `ET Gold`).
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
pub struct WaterSplashMaterial {
    #[uniform(0)]
    pub params: WaterSplashUniform,
}

impl Material for WaterSplashMaterial {
    fn fragment_shader() -> ShaderRef {
        WATER_SPLASH_SHADER_HANDLE.into()
    }

    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Blend
    }

    fn enable_prepass() -> bool {
        false
    }

    fn enable_shadows() -> bool {
        false
    }

    fn specialize(
        _pipeline: &MaterialPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        _layout: &MeshVertexBufferLayoutRef,
        _key: MaterialPipelineKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        descriptor.primitive.cull_mode = None;
        Ok(())
    }
}

/// Shared splash meshes, quantized-alpha material cache, and the oldest-first live splash queue
/// enforcing [`MAX_WATER_SPLASHES`].
#[derive(Resource, Default)]
pub struct WaterSplashAssets {
    ring: Option<Handle<Mesh>>,
    ripples: Option<Handle<Mesh>>,
    foam: Option<Handle<Mesh>>,
    disc: Option<Handle<Mesh>>,
    crown: Option<Handle<Mesh>>,
    materials: HashMap<[u8; 4], Handle<StandardMaterial>>,
    live: VecDeque<Entity>,
    seed_seq: u32,
}

/// Flat mesh in the `XY` plane (facing `+Z`, like [`Annulus`]) built from concentric loops at
/// the `(radius, opacity)` pairs of `profile`. The opacity rides in the vertex colour alpha, so
/// one shared material draws soft-edged bands.
fn radial_profile_mesh(profile: &[(f32, f32)], segments: u32) -> Mesh {
    let segments = segments.max(3);
    let per_loop = segments + 1;
    let vertex_count = profile.len() * per_loop as usize;
    let mut positions = Vec::with_capacity(vertex_count);
    let mut colors = Vec::with_capacity(vertex_count);
    let mut uvs = Vec::with_capacity(vertex_count);
    for &(radius, opacity) in profile {
        for seg in 0..per_loop {
            let angle = seg as f32 / segments as f32 * std::f32::consts::TAU;
            let (sin, cos) = angle.sin_cos();
            positions.push([radius * cos, radius * sin, 0.0]);
            colors.push([1.0, 1.0, 1.0, opacity]);
            uvs.push([0.5 + 0.5 * radius * cos, 0.5 - 0.5 * radius * sin]);
        }
    }
    let loops = u32::try_from(profile.len()).unwrap_or(1);
    let mut indices = Vec::with_capacity((loops.saturating_sub(1) * segments * 6) as usize);
    for ring in 0..loops.saturating_sub(1) {
        for seg in 0..segments {
            let inner = ring * per_loop + seg;
            let outer = inner + per_loop;
            indices.extend_from_slice(&[inner, outer, outer + 1, inner, outer + 1, inner + 1]);
        }
    }
    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, 0.0, 1.0]; vertex_count])
    .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uvs)
    .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, colors)
    .with_inserted_indices(Indices::U32(indices))
}

/// Unit circular disc in the `XY` plane (facing `+Z`, UV `0..1`) used by [`WaterSplashMaterial`]
/// for ripples and organic lacy foam.
fn splash_disc_mesh(segments: u32) -> Mesh {
    let segments = segments.max(12);
    let vertex_count = segments as usize + 2;
    let mut positions = Vec::with_capacity(vertex_count);
    let mut normals = Vec::with_capacity(vertex_count);
    let mut uvs = Vec::with_capacity(vertex_count);
    positions.push([0.0, 0.0, 0.0]);
    normals.push([0.0, 0.0, 1.0]);
    uvs.push([0.5, 0.5]);
    for seg in 0..=segments {
        let angle = seg as f32 / segments as f32 * std::f32::consts::TAU;
        let (sin, cos) = angle.sin_cos();
        positions.push([cos, sin, 0.0]);
        normals.push([0.0, 0.0, 1.0]);
        uvs.push([0.5 + 0.5 * cos, 0.5 - 0.5 * sin]);
    }
    let mut indices = Vec::with_capacity(segments as usize * 3);
    for seg in 0..segments {
        indices.extend_from_slice(&[0, seg + 1, seg + 2]);
    }
    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, normals)
    .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uvs)
    .with_inserted_indices(Indices::U32(indices))
}

/// Hollow outward-flaring 3D liquid splash crown skirt in local `+Z`-up space (matching the
/// surface-normal alignment `Quat::from_rotation_arc(Vec3::Z, up)`): radius grows from `0.36` at
/// the waterline (`z = 0`, `uv.y = 0`) to `1.0` at the tearing upper rim (`z = 1`, `uv.y = 1`).
fn splash_crown_mesh(segments: u32, rings: u32) -> Mesh {
    let segments = segments.max(12);
    let rings = rings.max(2);
    let cols = segments + 1;
    let vertex_count = (rings + 1) as usize * cols as usize;
    let mut positions = Vec::with_capacity(vertex_count);
    let mut normals = Vec::with_capacity(vertex_count);
    let mut uvs = Vec::with_capacity(vertex_count);

    for r in 0..=rings {
        let v = r as f32 / rings as f32;
        // Concave tulip flare: narrow base at the impact cavity, flaring outward toward the lip.
        let radius = 0.36 + 0.64 * v.powf(1.35);
        let z = v;
        let dr_dz = 0.64 * 1.35 * v.max(0.05).powf(0.35);
        for seg in 0..=segments {
            let u = seg as f32 / segments as f32;
            let angle = u * std::f32::consts::TAU;
            let (sin, cos) = angle.sin_cos();
            positions.push([radius * cos, radius * sin, z]);
            let n = Vec3::new(cos, sin, -dr_dz * 0.45).normalize_or(Vec3::new(cos, sin, 0.0));
            normals.push(n.to_array());
            uvs.push([u, v]);
        }
    }

    let mut indices = Vec::with_capacity((rings * segments * 6) as usize);
    for r in 0..rings {
        for seg in 0..segments {
            let a = r * cols + seg;
            let b = a + cols;
            indices.extend_from_slice(&[a, a + 1, b, a + 1, b + 1, b]);
        }
    }

    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, normals)
    .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uvs)
    .with_inserted_indices(Indices::U32(indices))
}

/// Clamps a water splash's horizontal radius against nearby dry shoreline edges using `clip` so
/// ripples and foam do not protrude far across dry concrete curbs or pool rims.
#[must_use]
fn shoreline_safe_radius(clip: &ClipMap, pos_bevy: Vec3, desired_radius: f32) -> f32 {
    if !pos_bevy.is_finite() || !desired_radius.is_finite() || desired_radius <= 8.0 {
        return desired_radius;
    }
    let et_origin = bevy_to_et_pos(pos_bevy) - glam::Vec3::Z * 3.0;
    if clip.point_contents(et_origin, 0) & CONTENTS_WATER == 0 {
        return desired_radius;
    }
    const DIRS: [glam::Vec3; 4] = [
        glam::Vec3::X,
        glam::Vec3::NEG_X,
        glam::Vec3::Y,
        glam::Vec3::NEG_Y,
    ];
    let mut best = desired_radius;
    for dir in DIRS {
        // Probe midpoint and outer edge; if either leaves water, tighten conservatively.
        if clip.point_contents(et_origin + dir * desired_radius, 0) & CONTENTS_WATER == 0 {
            let mid = desired_radius * 0.55;
            if clip.point_contents(et_origin + dir * mid, 0) & CONTENTS_WATER == 0 {
                best = best.min((desired_radius * 0.42).max(8.0));
            } else {
                best = best.min((desired_radius * 0.72).max(10.0));
            }
        }
    }
    best
}

/// Resolves the map's linear water-body absorption tint from `waterfogvars` (with a cool natural
/// alpine fallback when a map defines no water fog).
#[must_use]
fn map_water_body_tint(fog: Option<&GlobalFogState>) -> Vec3 {
    let Some(spec) = fog.and_then(|f| f.water.as_ref()) else {
        return DEFAULT_WATER_BODY_TINT;
    };
    if !spec.color.is_finite() {
        return DEFAULT_WATER_BODY_TINT;
    }
    let lin = Color::srgb(
        spec.color.x.clamp(0.0, 1.0),
        spec.color.y.clamp(0.0, 1.0),
        spec.color.z.clamp(0.0, 1.0),
    )
    .to_linear();
    // Keep water tint rich without collapsing to pitch black in murky tunnels.
    Vec3::new(lin.red, lin.green, lin.blue).clamp(Vec3::splat(0.04), Vec3::splat(0.65))
}

impl WaterSplashAssets {
    fn quantize_rgb(v: f32) -> u8 {
        (sanitize_unit(v, 1.0) * f32::from(SPLASH_RGB_STEPS)).round() as u8
    }

    fn quantize_alpha(alpha: f32) -> u8 {
        (sanitize_unit(alpha, 0.0) * f32::from(SPLASH_ALPHA_STEPS)).round() as u8
    }

    /// Drops cached splash materials no longer referenced by any live splash entity.
    fn prune_unused_materials(&mut self) {
        self.materials.retain(|_, handle| match handle {
            Handle::Strong(arc) => Arc::strong_count(arc) > 1,
            Handle::Uuid(..) => true,
        });
    }

    /// Clears cached splash materials and live splash entity tracking on map unload.
    pub fn clear(&mut self) {
        self.materials.clear();
        self.live.clear();
    }

    /// Shared circular disc mesh for shader-driven ripples and foam.
    fn disc_mesh(&mut self, meshes: &mut Assets<Mesh>) -> Handle<Mesh> {
        self.disc
            .get_or_insert_with(|| meshes.add(splash_disc_mesh(SOFT_MESH_SEGMENTS)))
            .clone()
    }

    /// Shared 3D flaring crown mesh for shader-driven splash crowns.
    fn crown_mesh(&mut self, meshes: &mut Assets<Mesh>) -> Handle<Mesh> {
        self.crown
            .get_or_insert_with(|| meshes.add(splash_crown_mesh(CROWN_SEGMENTS, CROWN_RINGS)))
            .clone()
    }

    #[allow(clippy::approx_constant)]
    fn next_seed(&mut self) -> f32 {
        self.seed_seq = self.seed_seq.wrapping_add(1);
        (self.seed_seq as f32 * 1.618_034) % 97.0
    }

    /// Shared mesh drawing `style` (built on first use).
    fn mesh_for(&mut self, meshes: &mut Assets<Mesh>, style: SplashStyle) -> Handle<Mesh> {
        let (slot, profile) = match style {
            SplashStyle::Ring => {
                return self
                    .ring
                    .get_or_insert_with(|| {
                        let mut mesh = Annulus::new(0.75, 1.0).mesh().build();
                        mesh.asset_usage = RenderAssetUsages::RENDER_WORLD;
                        meshes.add(mesh)
                    })
                    .clone();
            }
            SplashStyle::Ripples => (&mut self.ripples, RIPPLE_PROFILE),
            SplashStyle::Foam => (&mut self.foam, FOAM_PROFILE),
        };
        slot.get_or_insert_with(|| meshes.add(radial_profile_mesh(profile, SOFT_MESH_SEGMENTS)))
            .clone()
    }

    fn material_for(
        &mut self,
        materials: &mut Assets<StandardMaterial>,
        color: [f32; 4],
        alpha_bucket: u8,
    ) -> Handle<StandardMaterial> {
        let key = [
            Self::quantize_rgb(color[0]),
            Self::quantize_rgb(color[1]),
            Self::quantize_rgb(color[2]),
            alpha_bucket,
        ];
        if !self.materials.contains_key(&key)
            && self.materials.len() > SPLASH_MATERIAL_PRUNE_THRESHOLD
        {
            self.prune_unused_materials();
        }
        self.materials
            .entry(key)
            .or_insert_with(|| {
                let alpha = f32::from(alpha_bucket) / f32::from(SPLASH_ALPHA_STEPS);
                materials.add(StandardMaterial {
                    base_color: Color::linear_rgba(
                        f32::from(key[0]) / f32::from(SPLASH_RGB_STEPS),
                        f32::from(key[1]) / f32::from(SPLASH_RGB_STEPS),
                        f32::from(key[2]) / f32::from(SPLASH_RGB_STEPS),
                        alpha,
                    ),
                    alpha_mode: AlphaMode::Blend,
                    unlit: true,
                    cull_mode: None,
                    double_sided: true,
                    ..default()
                })
            })
            .clone()
    }
}

/// Scale and alpha of a `style` splash at normalized age `t` (`0..=1`). Rings grow from 30 % to
/// full radius while fading out. Ripples and foam fade in over their first moments instead of
/// popping, run out fast and slow down as they spread, and thin away well before they stop:
/// ripples start near the body and reach their full radius, foam only swells a little around
/// where it formed.
#[must_use]
fn splash_style_curve(style: SplashStyle, t: f32, radius: f32, alpha: f32) -> (f32, f32) {
    let t = sanitize_unit(t, 1.0);
    let radius = if radius.is_finite() {
        radius.max(0.0)
    } else {
        1.0
    };
    let alpha = sanitize_unit(alpha, 0.0);
    let (start, fade_power) = match style {
        SplashStyle::Ring => return (radius * (0.3 + 0.7 * t), alpha * (1.0 - t)),
        SplashStyle::Ripples => (0.15, 1.5),
        SplashStyle::Foam => (0.55, 2.0),
    };
    let spread = 1.0 - (1.0 - t) * (1.0 - t);
    let fade_in = (t / 0.1).min(1.0);
    (
        radius * (start + (1.0 - start) * spread),
        alpha * fade_in * (1.0 - t).powf(fade_power),
    )
}

/// Scale `(xy_radius, z_height)` of a 3D liquid splash crown at normalized age `t` (`0..=1`):
/// launches steeply upward and flares outward before collapsing back into the surface.
#[must_use]
fn crown_scale_curve(t: f32, radius: f32, height: f32) -> (f32, f32) {
    let t = sanitize_unit(t, 1.0);
    let r = if radius.is_finite() {
        radius.max(1.0)
    } else {
        8.0
    };
    let h = if height.is_finite() {
        height.max(1.0)
    } else {
        10.0
    };
    let spread = 1.0 - (1.0 - t) * (1.0 - t);
    let xy = r * (0.42 + 0.72 * spread);
    // Asymmetric ballistic arc: shoots up fast (peaking ~t = 0.34), then subsides.
    let rise = (t / 0.34).min(1.0);
    let rise_ease = 1.0 - (1.0 - rise) * (1.0 - rise);
    let fall = ((t - 0.34) / 0.66).clamp(0.0, 1.0);
    let arch = rise_ease * (1.0 - 0.58 * fall * fall);
    (xy, (h * arch).max(0.5))
}

#[inline]
fn sanitize_unit(v: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        fallback
    }
}

/// Read-only scene and Visual Lab context used by [`spawn_water_splashes_system`].
#[derive(SystemParam)]
pub struct SplashSceneContext<'w> {
    loaded_map: Option<Res<'w, LoadedMapAssets>>,
    collision: Option<Res<'w, MapCollision>>,
    fog: Option<Res<'w, GlobalFogState>>,
    vl_config: Option<Res<'w, VisualLabConfig>>,
    vl_cached: Option<Res<'w, CachedEffectiveVisualLab>>,
    vl_runtime: Option<Res<'w, VisualLabRuntimeAssets>>,
    settings: Option<Res<'w, RenderSettings>>,
}

/// Spawns rings for [`WaterSplashEvent`]s, keeping at most [`MAX_WATER_SPLASHES`] alive by
/// despawning the oldest ring first.
///
/// Under `VisualPreset::EtGold` with `r_expWaterSplashes 1` (and when [`WaterSplashMaterial`]
/// storage is present), spawns shader-driven dispersive ripples, lacy whitewater foam, and a
/// companion 3D liquid crown skirt. Under `Classic`, per-map opt-out, or minimal unit-test apps,
/// falls back cleanly to the stock quantized [`StandardMaterial`] path.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn spawn_water_splashes_system(
    mut commands: Commands,
    mut events: MessageReader<WaterSplashEvent>,
    mut assets: ResMut<WaterSplashAssets>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut water_materials: Option<ResMut<Assets<WaterSplashMaterial>>>,
    ctx: SplashSceneContext<'_>,
    cameras: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    alive: Query<(), With<WaterSplash>>,
) {
    if events.is_empty() {
        return;
    }
    // Spawns from earlier runs are applied by now; drop rings that already faded out.
    assets.live.retain(|&e| alive.contains(e));
    let bsp = ctx.loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
    let enhanced = water_materials.is_some()
        && ctx
            .vl_config
            .as_deref()
            .zip(ctx.settings.as_deref())
            .is_some_and(|(cfg, rs)| {
                let eff = ctx.loaded_map.as_deref().map_or_else(
                    || cfg.effective(rs.preset, None),
                    |lm| CachedEffectiveVisualLab::resolve(ctx.vl_cached.as_deref(), cfg, rs, lm),
                );
                eff.water_splashes
            });
    let water_body = map_water_body_tint(ctx.fog.as_deref());
    let (sun_dir, sun_strength) =
        ctx.vl_runtime
            .as_deref()
            .map_or((Vec3::new(0.35, 0.85, 0.35).normalize(), 0.55), |rt| {
                let dir = rt.sun_dir_bevy.normalize_or(Vec3::Y);
                let strength = if !rt.has_sun {
                    0.25
                } else if rt.sun_is_moon {
                    0.35
                } else {
                    0.85
                };
                (dir, strength)
            });
    let cam_pose = cameras.iter().next().copied();
    let active_fog = ctx
        .fog
        .as_deref()
        .and_then(|f| f.server.or(f.global_override).or(f.map));
    let fog_linear = active_fog.map_or(Vec3::ZERO, |spec| {
        let lin = Color::srgb(
            spec.color.x.clamp(0.0, 1.0),
            spec.color.y.clamp(0.0, 1.0),
            spec.color.z.clamp(0.0, 1.0),
        )
        .to_linear();
        Vec3::new(lin.red, lin.green, lin.blue)
    });
    let clip = ctx.collision.as_deref().and_then(|c| c.clip.as_deref());

    for ev in events.read() {
        // Reject events with non-finite coordinates before creating transforms.
        if !ev.pos.is_finite() {
            continue;
        }
        let up = if ev.normal.is_finite() {
            ev.normal.normalize_or(Vec3::Y)
        } else {
            Vec3::Y
        };
        let mut radius = if ev.radius.is_finite() {
            ev.radius.clamp(1.0, 2048.0)
        } else {
            16.0
        };
        let duration = if ev.duration_sec.is_finite() {
            ev.duration_sec.clamp(0.05, 30.0)
        } else {
            0.5
        };
        let mut color = [
            sanitize_unit(ev.color[0], 1.0),
            sanitize_unit(ev.color[1], 1.0),
            sanitize_unit(ev.color[2], 1.0),
            sanitize_unit(ev.color[3], 0.0),
        ];
        // Ripples and foam are unlit like the ring, so take the local light level up front:
        // white water in a dark tunnel must not glow.
        if ev.style != SplashStyle::Ring || enhanced {
            let light =
                compute_particle_light_tint(ev.pos, LitParticleKind::DustOrDebris, bsp, None, &[]);
            for (channel, gain) in color.iter_mut().zip(light.to_array()) {
                *channel *= gain.clamp(0.0, 1.0);
            }
        }
        let delay = if ev.delay_sec.is_finite() {
            ev.delay_sec.clamp(0.0, 10.0)
        } else {
            0.0
        };

        if enhanced && let Some(water_mats) = water_materials.as_deref_mut() {
            if let Some(clip) = clip {
                radius = shoreline_safe_radius(clip, ev.pos, radius);
            }
            let fog_alpha = match (active_fog, cam_pose) {
                (Some(spec), Some(cam)) => {
                    let forward_z = (ev.pos - cam.translation()).dot(*cam.forward()).max(0.0);
                    global_fog_alpha(&spec, forward_z)
                }
                _ => 0.0,
            };
            let kind = match ev.style {
                SplashStyle::Foam => EnhancedSplashKind::Foam,
                SplashStyle::Ripples | SplashStyle::Ring => EnhancedSplashKind::Ripples,
            };
            let disc = assets.disc_mesh(&mut meshes);
            let seed = assets.next_seed();
            let base_alpha = (color[3]
                * if kind == EnhancedSplashKind::Foam {
                    1.35
                } else {
                    1.25
                })
            .clamp(0.0, 1.0);
            let (scale, _) = splash_style_curve(ev.style, 0.0, radius, base_alpha);
            let mat = water_mats.add(WaterSplashMaterial {
                params: WaterSplashUniform {
                    params: Vec4::new(0.0, kind.shader_code(), seed, base_alpha),
                    color: Vec4::new(color[0], color[1], color[2], radius),
                    water_tint: water_body.extend(sun_strength),
                    sun_dir: sun_dir.extend(fog_alpha),
                    fog_color: fog_linear.extend(1.0),
                },
            });
            let splash = commands
                .spawn((
                    Name::new("WaterSplash"),
                    Mesh3d(disc),
                    MeshMaterial3d(mat),
                    Transform::from_translation(ev.pos + up * 0.55)
                        .with_rotation(Quat::from_rotation_arc(Vec3::Z, up))
                        .with_scale(Vec3::splat(scale)),
                    if delay > 0.0 {
                        Visibility::Hidden
                    } else {
                        Visibility::Inherited
                    },
                    bevy::light::NotShadowCaster,
                    bevy::light::NotShadowReceiver,
                    WaterSplash {
                        age: -delay,
                        duration,
                        radius,
                        color,
                        style: ev.style,
                        last_alpha_bucket: 0,
                    },
                    EnhancedWaterSplash {
                        kind,
                        crown_height: 0.0,
                    },
                ))
                .id();
            if assets.live.len() >= MAX_WATER_SPLASHES
                && let Some(oldest) = assets.live.pop_front()
            {
                commands.entity(oldest).try_despawn();
            }
            assets.live.push_back(splash);

            // Companion 3D translucent liquid splash crown on impact (one per Foam event).
            if ev.style == SplashStyle::Foam && delay <= 0.0 {
                let crown_mesh = assets.crown_mesh(&mut meshes);
                let crown_seed = assets.next_seed();
                let crown_radius = (radius * 0.72).clamp(5.5, 44.0);
                let crown_height = (radius * 0.92).clamp(7.5, 58.0);
                let crown_duration = (0.28 + radius * 0.0045).clamp(0.28, 0.56);
                let crown_alpha = (color[3] * 1.45).clamp(0.28, 0.85);
                let (xy, z) = crown_scale_curve(0.0, crown_radius, crown_height);
                let crown_mat = water_mats.add(WaterSplashMaterial {
                    params: WaterSplashUniform {
                        params: Vec4::new(
                            0.0,
                            EnhancedSplashKind::Crown.shader_code(),
                            crown_seed,
                            crown_alpha,
                        ),
                        color: Vec4::new(color[0], color[1], color[2], crown_radius),
                        water_tint: water_body.extend(sun_strength),
                        sun_dir: sun_dir.extend(fog_alpha),
                        fog_color: fog_linear.extend(1.0),
                    },
                });
                let crown = commands
                    .spawn((
                        Name::new("WaterSplashCrown"),
                        Mesh3d(crown_mesh),
                        MeshMaterial3d(crown_mat),
                        Transform::from_translation(ev.pos + up * 0.25)
                            .with_rotation(Quat::from_rotation_arc(Vec3::Z, up))
                            .with_scale(Vec3::new(xy, xy, z)),
                        Visibility::Inherited,
                        bevy::light::NotShadowCaster,
                        bevy::light::NotShadowReceiver,
                        WaterSplash {
                            age: 0.0,
                            duration: crown_duration,
                            radius: crown_radius,
                            color,
                            style: SplashStyle::Foam,
                            last_alpha_bucket: 0,
                        },
                        EnhancedWaterSplash {
                            kind: EnhancedSplashKind::Crown,
                            crown_height,
                        },
                    ))
                    .id();
                if assets.live.len() >= MAX_WATER_SPLASHES
                    && let Some(oldest) = assets.live.pop_front()
                {
                    commands.entity(oldest).try_despawn();
                }
                assets.live.push_back(crown);
            }
            continue;
        }

        let ring = assets.mesh_for(&mut meshes, ev.style);
        let (scale, alpha) = splash_style_curve(ev.style, 0.0, radius, color[3]);
        let alpha_bucket = WaterSplashAssets::quantize_alpha(alpha);
        let material = assets.material_for(&mut materials, color, alpha_bucket);
        let splash = commands
            .spawn((
                Name::new("WaterSplash"),
                Mesh3d(ring),
                MeshMaterial3d(material),
                // The mesh lies in its XY plane; face it along the surface normal and lift it
                // slightly off the water to avoid z-fighting.
                Transform::from_translation(ev.pos + up * 0.5)
                    .with_rotation(Quat::from_rotation_arc(Vec3::Z, up))
                    .with_scale(Vec3::splat(scale)),
                if delay > 0.0 {
                    Visibility::Hidden
                } else {
                    Visibility::Inherited
                },
                bevy::light::NotShadowCaster,
                bevy::light::NotShadowReceiver,
                WaterSplash {
                    age: -delay,
                    duration,
                    radius,
                    color,
                    style: ev.style,
                    last_alpha_bucket: alpha_bucket,
                },
            ))
            .id();
        if assets.live.len() >= MAX_WATER_SPLASHES
            && let Some(oldest) = assets.live.pop_front()
        {
            commands.entity(oldest).try_despawn();
        }
        assets.live.push_back(splash);
    }
}

/// Expands, fades and despawns both classic quantized-alpha splashes and shader-driven `ET Gold`
/// splashes (ripples, lacy foam, and 3D liquid crowns).
#[allow(clippy::type_complexity)]
pub fn animate_water_splashes_system(
    mut commands: Commands,
    time: Res<Time>,
    mut assets: ResMut<WaterSplashAssets>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut water_materials: Option<ResMut<Assets<WaterSplashMaterial>>>,
    mut splashes: Query<(
        Entity,
        &mut WaterSplash,
        &mut Transform,
        Option<&mut MeshMaterial3d<StandardMaterial>>,
        Option<&MeshMaterial3d<WaterSplashMaterial>>,
        Option<&EnhancedWaterSplash>,
        &mut Visibility,
    )>,
) {
    let dt = time.delta_secs();
    for (entity, mut splash, mut transform, std_mat, water_mat, enhanced, mut visibility) in
        &mut splashes
    {
        splash.age += dt;
        // Still waiting out its delay.
        if splash.age < 0.0 {
            continue;
        }
        visibility.set_if_neq(Visibility::Inherited);
        let t = splash.age / splash.duration;
        if t >= 1.0 {
            commands.entity(entity).try_despawn();
            continue;
        }
        if let (Some(enhanced), Some(water_mat), Some(water_mats)) =
            (enhanced, water_mat, water_materials.as_deref_mut())
        {
            match enhanced.kind {
                EnhancedSplashKind::Crown => {
                    let (xy, z) = crown_scale_curve(t, splash.radius, enhanced.crown_height);
                    transform.scale = Vec3::new(xy, xy, z);
                }
                EnhancedSplashKind::Ripples | EnhancedSplashKind::Foam => {
                    let (scale, _) =
                        splash_style_curve(splash.style, t, splash.radius, splash.color[3]);
                    transform.scale = Vec3::splat(scale);
                }
            }
            if let Some(mut mat) = water_mats.get_mut(&water_mat.0) {
                mat.params.params.x = t.clamp(0.0, 1.0);
            }
            continue;
        }
        if let Some(mut mat_handle) = std_mat {
            let (scale, alpha) =
                splash_style_curve(splash.style, t, splash.radius, splash.color[3]);
            transform.scale = Vec3::splat(scale);
            let alpha_bucket = WaterSplashAssets::quantize_alpha(alpha);
            if alpha_bucket != splash.last_alpha_bucket {
                splash.last_alpha_bucket = alpha_bucket;
                mat_handle.0 = assets.material_for(&mut materials, splash.color, alpha_bucket);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy::light::NotShadowReceiver;

    use super::*;

    #[test]
    fn splash_grows_and_fades() {
        let ring = |t: f32| splash_style_curve(SplashStyle::Ring, t, 20.0, 0.8);
        let (s0, a0) = ring(0.0);
        let (s1, a1) = ring(1.0);
        assert!((s0 - 6.0).abs() < 1e-5 && (a0 - 0.8).abs() < 1e-5);
        assert!((s1 - 20.0).abs() < 1e-5 && a1.abs() < 1e-5);
        assert_eq!(ring(2.0), ring(1.0));
    }

    #[test]
    fn ripples_and_foam_fade_in_spread_and_die_out() {
        for style in [SplashStyle::Ripples, SplashStyle::Foam] {
            let (s0, a0) = splash_style_curve(style, 0.0, 40.0, 0.6);
            let (s_mid, a_mid) = splash_style_curve(style, 0.3, 40.0, 0.6);
            let (s1, a1) = splash_style_curve(style, 1.0, 40.0, 0.6);
            // Nothing pops in at full strength, and nothing is left at the end.
            assert!(a0.abs() < 1e-5 && a1.abs() < 1e-5, "{style:?}");
            assert!(a_mid > 0.1 && a_mid < 0.6, "{style:?}");
            assert!(s0 < s_mid && s_mid < s1, "{style:?}");
            assert!((s1 - 40.0).abs() < 1e-4, "{style:?}");
            // Most of the spreading happens early.
            assert!(s_mid - s0 > (s1 - s0) * 0.45, "{style:?}");
            let (s_nan, a_nan) = splash_style_curve(style, f32::NAN, f32::NAN, f32::NAN);
            assert!(s_nan.is_finite() && a_nan.is_finite());
        }
        // Ripples run out from the body; foam stays close to where it formed.
        let ripples = splash_style_curve(SplashStyle::Ripples, 0.0, 40.0, 0.6).0;
        let foam = splash_style_curve(SplashStyle::Foam, 0.0, 40.0, 0.6).0;
        assert!(ripples < foam);
    }

    #[test]
    fn soft_meshes_feather_every_band_to_nothing() {
        let segments = SOFT_MESH_SEGMENTS;
        for profile in [RIPPLE_PROFILE, FOAM_PROFILE] {
            // The rim is always transparent, so the mesh never ends in a hard edge.
            assert_eq!(profile.last().map(|p| p.1), Some(0.0));
            assert!(profile.windows(2).all(|w| w[0].0 < w[1].0));
            let mesh = radial_profile_mesh(profile, segments);
            let vertices = profile.len() * (segments as usize + 1);
            assert_eq!(mesh.count_vertices(), vertices);
            assert!(mesh.attribute(Mesh::ATTRIBUTE_COLOR).is_some());
            let Some(Indices::U32(indices)) = mesh.indices() else {
                panic!("u32 indices");
            };
            assert_eq!(indices.len(), (profile.len() - 1) * segments as usize * 6);
            assert!(indices.iter().all(|&i| (i as usize) < vertices));
        }
    }

    #[test]
    fn delayed_splashes_stay_hidden_until_their_turn() {
        let mut app = App::new();
        app.init_resource::<WaterSplashAssets>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Time>()
            .add_message::<WaterSplashEvent>()
            .add_systems(
                Update,
                (spawn_water_splashes_system, animate_water_splashes_system).chain(),
            );
        let event = |delay_sec| WaterSplashEvent {
            pos: Vec3::ZERO,
            normal: Vec3::Y,
            radius: 30.0,
            duration_sec: 2.0,
            color: [0.9, 0.95, 1.0, 0.5],
            style: SplashStyle::Ripples,
            delay_sec,
        };
        {
            let mut msgs = app.world_mut().resource_mut::<Messages<WaterSplashEvent>>();
            msgs.write(event(0.0));
            msgs.write(event(0.25));
        }
        let visible = |app: &mut App| {
            let mut q = app.world_mut().query::<(&WaterSplash, &Visibility)>();
            let mut rows: Vec<_> = q
                .iter(app.world())
                .map(|(s, v)| (s.age, *v == Visibility::Hidden))
                .collect();
            rows.sort_by(|a, b| a.0.total_cmp(&b.0));
            rows
        };
        app.update();
        app.update();
        let rows = visible(&mut app);
        assert_eq!(rows.len(), 2);
        // The delayed train is still waiting (negative age, hidden); the first already shows.
        assert!(rows[0].0 < 0.0 && rows[0].1);
        assert!(rows[1].0 >= 0.0 && !rows[1].1);

        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_millis(300));
        app.update();
        let rows = visible(&mut app);
        assert!(rows.iter().all(|&(age, hidden)| age >= 0.0 && !hidden));
    }

    #[test]
    fn water_splashes_are_capped_and_oldest_evicted() {
        let mut app = App::new();
        app.init_resource::<WaterSplashAssets>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .add_message::<WaterSplashEvent>()
            .add_systems(Update, spawn_water_splashes_system);

        let total = MAX_WATER_SPLASHES + 20;
        for frame in 0..2 {
            {
                let mut msgs = app.world_mut().resource_mut::<Messages<WaterSplashEvent>>();
                for i in 0..total / 2 {
                    msgs.write(WaterSplashEvent {
                        pos: Vec3::new((frame * (total / 2) + i) as f32, 0.0, 0.0),
                        normal: Vec3::Y,
                        radius: 16.0,
                        duration_sec: 5.0,
                        color: [0.8, 0.9, 1.0, 0.7],
                        style: SplashStyle::Ring,
                        delay_sec: 0.0,
                    });
                }
            }
            app.update();
        }

        let mut q = app
            .world_mut()
            .query_filtered::<(&Transform, Has<NotShadowReceiver>), With<WaterSplash>>();
        let rows: Vec<(f32, bool)> = q
            .iter(app.world())
            .map(|(tf, no_shadow)| (tf.translation.x, no_shadow))
            .collect();
        assert_eq!(rows.len(), MAX_WATER_SPLASHES);
        assert!(rows.iter().all(|&(_, no_shadow)| no_shadow));
        let oldest_kept = rows.iter().map(|&(x, _)| x).fold(f32::INFINITY, f32::min);
        assert_eq!(oldest_kept, (total - MAX_WATER_SPLASHES) as f32);

        // Ring mesh is GPU-only (RENDER_WORLD) and cached material uses linear RGBA.
        let assets = app.world().resource::<WaterSplashAssets>();
        let ring_handle = assets.ring.as_ref().expect("ring mesh");
        let ring = app
            .world()
            .resource::<Assets<Mesh>>()
            .get(ring_handle)
            .unwrap();
        assert_eq!(ring.asset_usage, RenderAssetUsages::RENDER_WORLD);
        let mat_handle = assets.materials.values().next().expect("cached material");
        let mat = app
            .world()
            .resource::<Assets<StandardMaterial>>()
            .get(mat_handle)
            .unwrap();
        assert!(matches!(mat.base_color, Color::LinearRgba(_)));
    }

    #[test]
    fn splash_materials_quantize_prune_clear_and_reject_non_finite_events() {
        let mut app = App::new();
        app.init_resource::<WaterSplashAssets>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .add_message::<WaterSplashEvent>()
            .add_systems(Update, spawn_water_splashes_system);

        // Non-finite position is skipped; non-finite radius/duration/color are sanitized.
        {
            let mut msgs = app.world_mut().resource_mut::<Messages<WaterSplashEvent>>();
            msgs.write(WaterSplashEvent {
                pos: Vec3::new(f32::NAN, 0.0, 0.0),
                normal: Vec3::Y,
                radius: 16.0,
                duration_sec: 1.0,
                color: [0.5, 0.5, 0.5, 0.8],
                style: SplashStyle::Ring,
                delay_sec: 0.0,
            });
            msgs.write(WaterSplashEvent {
                pos: Vec3::new(10.0, 20.0, 30.0),
                normal: Vec3::NAN,
                radius: f32::INFINITY,
                duration_sec: f32::NAN,
                color: [f32::NAN, f32::NEG_INFINITY, 0.5, 0.8],
                style: SplashStyle::Ripples,
                delay_sec: f32::NAN,
            });
        }
        app.update();
        let mut q = app.world_mut().query::<(&Transform, &WaterSplash)>();
        let spawned: Vec<_> = q.iter(app.world()).collect();
        assert_eq!(spawned.len(), 1);
        assert!(spawned[0].0.translation.is_finite() && spawned[0].0.scale.is_finite());
        assert!(spawned[0].1.duration.is_finite() && spawned[0].1.radius.is_finite());

        // Populate > SPLASH_MATERIAL_PRUNE_THRESHOLD unreferenced entries and verify pruning + clear.
        let mut assets = WaterSplashAssets::default();
        let mut mats = Assets::<StandardMaterial>::default();
        for i in 0..80_u32 {
            let r = (i % 32) as f32 / 31.0;
            let g = ((i / 32) % 32) as f32 / 31.0;
            let _ = assets.material_for(&mut mats, [r, g, 0.5, 1.0], 8);
        }
        assert!(assets.materials.len() <= SPLASH_MATERIAL_PRUNE_THRESHOLD + 1);
        assets.clear();
        assert!(assets.materials.is_empty());
        assert!(assets.live.is_empty());
    }
}

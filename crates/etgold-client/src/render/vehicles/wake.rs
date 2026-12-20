//! Continuous hydrodynamic wakes (Kelvin V-waves, churning propeller wash, bow waves, and
//! waterline spray) for floating vehicles (`VehicleClass::Watercraft` / `Amphibious`).
//!
//! Runs in `PostUpdate` immediately after [`super::sync_vehicle_entities_system`] so every wake
//! attaches pixel-locked to the rendered hull pose (predicted for local crew, smoothed for remote
//! boats) without duplicating vehicle smoothing.

mod mesh;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use bevy::asset::uuid_handle;
use bevy::camera::primitives::Aabb;
use bevy::camera::visibility::NoAutoAabb;
use bevy::ecs::system::SystemParam;
use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::mesh::MeshVertexBufferLayoutRef;
use bevy::pbr::{MaterialPipeline, MaterialPipelineKey};
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, RenderPipelineDescriptor, ShaderType, SpecializedMeshPipelineError,
};
use bevy::shader::ShaderRef;
use etgold_physics::ClipMap;
use etgold_physics::contents::CONTENTS_WATER;

pub use mesh::{
    BoatWakeHullDims, BoatWakeStepOutcome, BoatWakeTrack, LiveBoatSample, MAX_WAKE_NODES,
    WAKE_MIN_SPEED, WAKE_SURFACE_LIFT, WAKE_TELEPORT_DIST, WakeNode, WakeRibbonBuffers,
    empty_wake_mesh,
};

use super::assets::ClientVehicleDefs;
use super::spawn::VehicleVisualRoot;
use crate::bridge::ClientGameSession;
use crate::render::PresentationClock;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::egw_world::{EgwWaterState, EgwWaterVolume};
use crate::render::fog::{FogMode, GlobalFogState, MapCollision};
use crate::render::multiview::MultiviewCamera;
use crate::render::shader_reload::{ShaderKind, register_embedded_shader};
use crate::render::sky::SkyPortalCamera;
use crate::render::splash::{SplashStyle, WaterSplashEvent};
use crate::render::visual_lab::VisualLabRuntimeAssets;
use crate::vfx::particle_lighting::{LitParticleKind, compute_particle_light_tint};
use crate::vfx::particles::{SpawnVfxEvent, VfxQuality};
use crate::vfx::{VfxResetWatch, advance_spawn_accumulator, clamp_visual_dt};

/// Stable handle of the embedded `boat_wake.wgsl` shader.
pub const BOAT_WAKE_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001403");

/// Embedded WESL source for [`BoatWakeMaterial`].
pub const BOAT_WAKE_SHADER_SOURCE: &str = include_str!("../../../assets/shaders/boat_wake.wgsl");

/// Default linear water body absorption tint when the map defines no `waterfogvars`.
const DEFAULT_WATER_BODY_TINT: Vec3 = Vec3::new(0.14, 0.28, 0.34);

/// Maximum camera distance (Quake units) at which moving boats emit 3D bow/stern spray particles.
/// The surface wake ribbon itself stays visible across the whole bay.
const WAKE_SPRAY_MAX_DIST: f32 = 2400.0;

/// Minimum boat horizontal speed (Quake units/sec) required before emitting bow/stern spray puffs.
const WAKE_SPRAY_MIN_SPEED: f32 = 85.0;

/// Binary search iterations used to locate the exact `CONTENTS_WATER` surface height above a keel.
const WATER_SURFACE_SEARCH_STEPS: usize = 10;

/// Registers the embedded `boat_wake.wgsl` shader under [`BOAT_WAKE_SHADER_HANDLE`].
pub fn register_boat_wake_shader(app: &mut App) {
    register_embedded_shader(
        app,
        &BOAT_WAKE_SHADER_HANDLE,
        "boat_wake.wgsl",
        "embedded://etgold_client/boat_wake.wesl",
        ShaderKind::Wesl,
        BOAT_WAKE_SHADER_SOURCE,
    );
}

/// GPU uniform uploaded by [`BoatWakeMaterial`] (`boat_wake.wgsl`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect, ShaderType)]
pub struct BoatWakeUniform {
    /// `rgb` = locally lit foam/highlight tint (linear), `a` = master opacity scale (`0..1`).
    pub foam_color: Vec4,
    /// `rgb` = linear map water body tint, `a` = sun specular strength (`0..1`).
    pub water_tint: Vec4,
    /// `xyz` = normalized Bevy sun direction (toward sun), `w` = per-boat deterministic seed.
    pub sun_dir: Vec4,
    /// `rgb` = linear global fog colour, `a` = fog mode (`0` = none, `1` = linear, `2` = exp).
    pub fog_color: Vec4,
    /// `x` = fog start (linear) or density (exp), `y` = fog end (linear), `z` = anim time (s).
    pub fog_and_time: Vec4,
}

/// Custom shader-driven water wake ribbon material for watercraft and swimming amphibious vehicles.
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
pub struct BoatWakeMaterial {
    #[uniform(0)]
    pub params: BoatWakeUniform,
}

impl Material for BoatWakeMaterial {
    fn fragment_shader() -> ShaderRef {
        BOAT_WAKE_SHADER_HANDLE.into()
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

/// Marker component attached to each spawned boat wake ribbon entity.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct BoatWakeRibbon;

/// GPU-backed wake trail entry (either attached to a live `entity_num` or detached and fading out).
#[derive(Debug)]
struct ActiveBoatWake {
    track: BoatWakeTrack,
    entity: Option<Entity>,
    mesh: Option<Handle<Mesh>>,
    material: Option<Handle<BoatWakeMaterial>>,
    visible: bool,
}

impl ActiveBoatWake {
    fn new(seed: f32) -> Self {
        Self {
            track: BoatWakeTrack::new(seed),
            entity: None,
            mesh: None,
            material: None,
            visible: false,
        }
    }
}

/// Persistent client state managing continuous wakes for all active and recently vanished boats.
#[derive(Resource, Default)]
pub struct BoatWakeState {
    /// Active wake tracks keyed by networked vehicle entity number.
    active: HashMap<i32, ActiveBoatWake>,
    /// Detached wakes left behind by despawned boats while their existing foam trails fade out.
    detached: Vec<ActiveBoatWake>,
    /// Reusable per-frame staging buffers shared across all wake mesh rebuilds.
    buffers: WakeRibbonBuffers,
    /// Reusable set of vehicle entity numbers observed on the current frame.
    seen: HashSet<i32>,
    /// Monotonic deterministic seed counter for new wakes.
    seed_seq: u32,
    /// Watches map / connection teardown so stale wakes are cleaned up cleanly.
    reset_watch: VfxResetWatch,
}

impl BoatWakeState {
    #[allow(clippy::approx_constant)]
    fn next_seed(&mut self) -> f32 {
        self.seed_seq = self.seed_seq.wrapping_add(1);
        (self.seed_seq as f32 * 1.618_034) % 97.0
    }

    /// Despawns all active and detached wake entities and clears tracked state.
    pub fn clear(&mut self, commands: &mut Commands) {
        for (_, wake) in self.active.drain() {
            if let Some(entity) = wake.entity {
                commands.entity(entity).try_despawn();
            }
        }
        for wake in self.detached.drain(..) {
            if let Some(entity) = wake.entity {
                commands.entity(entity).try_despawn();
            }
        }
        self.seen.clear();
        self.buffers.clear();
    }

    /// Number of currently tracked live boat wakes.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    /// Number of detached fading wakes currently lingering on the water.
    #[must_use]
    pub fn detached_count(&self) -> usize {
        self.detached.len()
    }
}

/// Probes whether a floating vehicle at `hull_origin_et` (Z-up) is currently in water, returning
/// the Bevy Y-up water surface elevation (`water_y`) when immersed.
///
/// Checks `ClipMap` first (covering classic BSP water, dynamic brush water, and EGW-backed
/// collision worlds) and falls back to [`EgwWaterVolume`] planes so `.egw` oceans/lagoons work
/// identically in offline/explore and synthetic capture modes.
#[must_use]
pub fn probe_boat_water_surface(
    hull_origin_et: glam::Vec3,
    fwd_et: glam::Vec3,
    dims: BoatWakeHullDims,
    hull_mins_z: f32,
    hull_maxs_z: f32,
    clip: Option<&ClipMap>,
    egw_volumes: &[EgwWaterVolume],
) -> Option<f32> {
    if !hull_origin_et.is_finite() || !fwd_et.is_finite() {
        return None;
    }
    let fwd = glam::Vec3::new(fwd_et.x, fwd_et.y, 0.0).normalize_or(glam::Vec3::X);
    let keel_z = hull_origin_et.z + if hull_mins_z.is_finite() { hull_mins_z } else { 0.0 } + 2.0;
    let hull_top_z = hull_origin_et.z
        + if hull_maxs_z.is_finite() {
            hull_maxs_z.max(24.0)
        } else {
            64.0
        };
    let max_surface_z = hull_top_z + 24.0;
    let search_top = (hull_top_z + 128.0).max(keel_z + dims.draft + 16.0);

    let offsets = [0.0_f32, dims.stern_x * 0.72, dims.bow_x * 0.72];

    if let Some(clip) = clip {
        for off in offsets {
            let probe = glam::Vec3::new(
                hull_origin_et.x + fwd.x * off,
                hull_origin_et.y + fwd.y * off,
                keel_z,
            );
            if (clip.point_contents(probe, 0) & CONTENTS_WATER) == 0 {
                continue;
            }
            let mut lo = keel_z;
            let mut hi = search_top;
            let water_z = if (clip.point_contents(glam::Vec3::new(probe.x, probe.y, hi), 0)
                & CONTENTS_WATER)
                != 0
            {
                hi
            } else {
                for _ in 0..WATER_SURFACE_SEARCH_STEPS {
                    let mid = 0.5 * (lo + hi);
                    if (clip.point_contents(glam::Vec3::new(probe.x, probe.y, mid), 0)
                        & CONTENTS_WATER)
                        != 0
                    {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                lo
            };
            if water_z <= max_surface_z {
                return Some(et_to_bevy_pos(glam::Vec3::new(probe.x, probe.y, water_z)).y);
            }
        }
    }

    if !egw_volumes.is_empty() {
        let mut best_z: Option<f32> = None;
        for off in offsets {
            let px = hull_origin_et.x + fwd.x * off;
            let py = hull_origin_et.y + fwd.y * off;
            for vol in egw_volumes {
                if px >= vol.mins.x
                    && px <= vol.maxs.x
                    && py >= vol.mins.y
                    && py <= vol.maxs.y
                    && keel_z >= vol.bottom_z
                    && keel_z <= vol.water_z
                    && vol.water_z <= max_surface_z
                    && best_z.is_none_or(|prev| vol.water_z > prev)
                {
                    best_z = Some(vol.water_z);
                }
            }
        }
        if let Some(water_z) = best_z {
            return Some(et_to_bevy_pos(glam::Vec3::new(0.0, 0.0, water_z)).y);
        }
    }

    None
}

/// Resolves the map's linear water-body absorption tint from `waterfogvars` (matching
/// `render/splash/meshes.rs`).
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
    Vec3::new(lin.red, lin.green, lin.blue).clamp(Vec3::splat(0.04), Vec3::splat(0.65))
}

/// Shared lighting, fog, and sun parameters computed once per frame for all active boat wakes.
#[derive(Debug, Clone, Copy)]
struct FrameWakeLighting {
    water_body: Vec3,
    sun_dir: Vec3,
    sun_strength: f32,
    fog_color: Vec4,
    fog_and_time: Vec4,
    master_alpha: f32,
}

impl FrameWakeLighting {
    fn from_scene(
        fog: Option<&GlobalFogState>,
        vl_runtime: Option<&VisualLabRuntimeAssets>,
        quality: VfxQuality,
        anim_time_sec: f32,
    ) -> Self {
        let water_body = map_water_body_tint(fog);
        let (sun_dir, sun_strength) = vl_runtime.map_or(
            (Vec3::new(0.35, 0.85, 0.35).normalize(), 0.55),
            |rt| {
                let dir = rt.sun_dir_bevy.normalize_or(Vec3::Y);
                let strength = if !rt.has_sun {
                    0.25
                } else if rt.sun_is_moon {
                    0.35
                } else {
                    0.85
                };
                (dir, strength)
            },
        );
        let active_fog = fog.and_then(|f| f.server.or(f.global_override).or(f.map));
        let (fog_color, fog_x, fog_y) = match active_fog {
            Some(spec) => {
                let lin = Color::srgb(
                    spec.color.x.clamp(0.0, 1.0),
                    spec.color.y.clamp(0.0, 1.0),
                    spec.color.z.clamp(0.0, 1.0),
                )
                .to_linear();
                let rgb = Vec3::new(lin.red, lin.green, lin.blue);
                match spec.mode {
                    FogMode::Linear { start, end } => (rgb.extend(1.0), start, end),
                    FogMode::Exponential { density } => (rgb.extend(2.0), density, 0.0),
                }
            }
            None => (Vec4::ZERO, 0.0, 0.0),
        };
        let master_alpha = match quality {
            VfxQuality::Classic => 0.72,
            VfxQuality::Enhanced | VfxQuality::Ultra => 0.88,
        };
        Self {
            water_body,
            sun_dir,
            sun_strength,
            fog_color,
            fog_and_time: Vec4::new(fog_x, fog_y, anim_time_sec, 0.0),
            master_alpha,
        }
    }

    fn uniform_for(
        &self,
        anchor: Vec3,
        seed: f32,
        bsp: Option<&etgold_bsp::BspMap>,
    ) -> BoatWakeUniform {
        let light = compute_particle_light_tint(
            anchor,
            LitParticleKind::DustOrDebris,
            bsp,
            None,
            &[],
        );
        let base_foam = Vec3::new(0.90, 0.95, 1.0);
        let lit_foam = Vec3::new(
            base_foam.x * light.x.clamp(0.0, 1.0),
            base_foam.y * light.y.clamp(0.0, 1.0),
            base_foam.z * light.z.clamp(0.0, 1.0),
        );
        BoatWakeUniform {
            foam_color: lit_foam.extend(self.master_alpha),
            water_tint: self.water_body.extend(self.sun_strength),
            sun_dir: self.sun_dir.extend(seed),
            fog_color: self.fog_color,
            fog_and_time: self.fog_and_time,
        }
    }
}

/// Read-only scene context consumed by [`update_boat_wakes_system`].
#[derive(SystemParam)]
pub struct BoatWakeSceneContext<'w, 's> {
    session: Option<Res<'w, ClientGameSession>>,
    client_defs: Option<Res<'w, ClientVehicleDefs>>,
    loaded_map: Option<Res<'w, LoadedMapAssets>>,
    collision: Option<Res<'w, MapCollision>>,
    egw_water: Option<Res<'w, EgwWaterState>>,
    fog: Option<Res<'w, GlobalFogState>>,
    vl_runtime: Option<Res<'w, VisualLabRuntimeAssets>>,
    vfx_quality: Option<Res<'w, VfxQuality>>,
    cameras: Query<
        'w,
        's,
        &'static GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
}

/// Syncs one [`ActiveBoatWake`]'s ribbon mesh, material uniform, transform, AABB, and visibility.
#[allow(clippy::too_many_arguments)]
fn sync_wake_visual(
    commands: &mut Commands,
    wake: &mut ActiveBoatWake,
    buffers: &mut WakeRibbonBuffers,
    meshes: &mut Assets<Mesh>,
    wake_materials: Option<&mut Assets<BoatWakeMaterial>>,
    ribbons: &mut Query<(&mut Transform, &mut Visibility, &mut Aabb), With<BoatWakeRibbon>>,
    lighting: &FrameWakeLighting,
    bsp: Option<&etgold_bsp::BspMap>,
) {
    let has_geom = wake.track.build_mesh_buffers(buffers);
    if !has_geom {
        if wake.visible
            && let Some(entity) = wake.entity
            && let Ok((_, mut vis, _)) = ribbons.get_mut(entity)
        {
            vis.set_if_neq(Visibility::Hidden);
        }
        wake.visible = false;
        return;
    }

    let Some(wake_mats) = wake_materials else {
        return;
    };

    let uniform = lighting.uniform_for(wake.track.anchor_pos, wake.track.seed, bsp);

    // Lazily spawn the wake ribbon entity only once the boat actually produces wake geometry.
    let (entity, mesh_handle, mat_handle) = match (wake.entity, &wake.mesh, &wake.material) {
        (Some(e), Some(m), Some(mat)) => (e, m.clone(), mat.clone()),
        _ => {
            let mut mesh = empty_wake_mesh();
            let aabb = buffers
                .write_to_mesh(&mut mesh)
                .unwrap_or_else(|| Aabb::from_min_max(Vec3::splat(-1.0), Vec3::splat(1.0)));
            let mesh_handle = meshes.add(mesh);
            let mat_handle = wake_mats.add(BoatWakeMaterial { params: uniform });
            let entity = commands
                .spawn((
                    Name::new("BoatWake"),
                    BoatWakeRibbon,
                    Mesh3d(mesh_handle.clone()),
                    MeshMaterial3d(mat_handle.clone()),
                    Transform::from_translation(wake.track.anchor_pos),
                    Visibility::Inherited,
                    aabb,
                    NoAutoAabb,
                    NotShadowCaster,
                    NotShadowReceiver,
                ))
                .id();
            wake.entity = Some(entity);
            wake.mesh = Some(mesh_handle);
            wake.material = Some(mat_handle);
            wake.visible = true;
            return;
        }
    };

    if let Some(mesh) = meshes.get_mut(&mesh_handle)
        && let Some(aabb) = buffers.write_to_mesh(mesh)
        && let Ok((mut tf, mut vis, mut cur_aabb)) = ribbons.get_mut(entity)
    {
        if tf.translation != wake.track.anchor_pos {
            tf.translation = wake.track.anchor_pos;
        }
        *cur_aabb = aabb;
        vis.set_if_neq(Visibility::Inherited);
        wake.visible = true;
    }
    if let Some(mat) = wake_mats.get_mut(&mat_handle)
        && mat.params != uniform
    {
        mat.params = uniform;
    }
}

/// `PostUpdate` (after `sync_vehicle_entities_system`, before `TransformSystems::Propagate`):
/// updates continuous Kelvin V-wakes, bow waves, waterline spray, and water-entry splashes for all
/// floating vehicles (`Watercraft` and `Amphibious`).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_boat_wakes_system(
    mut commands: Commands,
    (time, clock): (Res<Time>, Option<Res<PresentationClock>>),
    mut wake_state: ResMut<BoatWakeState>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut wake_materials: Option<ResMut<Assets<BoatWakeMaterial>>>,
    ctx: BoatWakeSceneContext<'_, '_>,
    vehicles: Query<(&VehicleVisualRoot, &Transform), Without<BoatWakeRibbon>>,
    mut ribbons: Query<(&mut Transform, &mut Visibility, &mut Aabb), With<BoatWakeRibbon>>,
    mut vfx_events: Option<ResMut<Messages<SpawnVfxEvent>>>,
    mut splash_events: Option<ResMut<Messages<WaterSplashEvent>>>,
    mut last_clock_epoch: Local<u64>,
) {
    let epoch_reset =
        PresentationClock::take_epoch_reset(clock.as_deref(), &mut last_clock_epoch);
    let connected = ctx
        .session
        .as_deref()
        .is_some_and(ClientGameSession::is_connected);
    let state_changed = wake_state
        .reset_watch
        .state_changed(ctx.loaded_map.as_deref(), connected);
    let reset_triggered =
        state_changed && wake_state.reset_watch.poll(ctx.loaded_map.as_deref(), connected);
    if epoch_reset || reset_triggered {
        wake_state.clear(&mut commands);
    }

    // Fast idle exit when there are no vehicles and no lingering wakes.
    if vehicles.is_empty() && wake_state.active.is_empty() && wake_state.detached.is_empty() {
        return;
    }

    let dt = clamp_visual_dt(time.delta_secs());
    let anim_time_sec =
        (PresentationClock::resolve_elapsed_secs_f64(clock.as_deref(), &time) % 3600.0) as f32;

    let registry = ctx.client_defs.as_deref().map(|d| &d.registry).or_else(|| {
        ctx.session
            .as_deref()
            .map(|s| &s.cgame.state.vehicle_defs)
    });
    let clip = ctx
        .session
        .as_deref()
        .and_then(|s| s.link.clipmap.as_deref())
        .or_else(|| ctx.collision.as_deref().and_then(|c| c.clip.as_deref()));
    let egw_volumes: &[EgwWaterVolume] = ctx
        .egw_water
        .as_deref()
        .map_or(&[], |w| w.volumes.as_slice());
    let bsp = ctx.loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
    let quality = ctx.vfx_quality.as_deref().copied().unwrap_or_default();
    let cam_pos = ctx.cameras.iter().next().map(GlobalTransform::translation);
    let lighting = FrameWakeLighting::from_scene(
        ctx.fog.as_deref(),
        ctx.vl_runtime.as_deref(),
        quality,
        anim_time_sec,
    );

    let wake_state = &mut *wake_state;
    wake_state.seen.clear();

    if let Some(registry) = registry {
        for (root, tf) in &vehicles {
            let Some(spec) = registry.get_spec(root.def_id) else {
                continue;
            };
            if !spec.class.can_float() {
                continue;
            }
            if !tf.translation.is_finite() {
                continue;
            }
            wake_state.seen.insert(root.entity_num);

            let dims = BoatWakeHullDims::from_spec(spec);
            let raw_fwd = tf.rotation * Vec3::X;
            let fwd_xz = Vec3::new(raw_fwd.x, 0.0, raw_fwd.z).normalize_or(Vec3::X);
            // Right-handed Bevy Y-up: `fwd_xz × +Y = horizontal starboard (+right)`.
            let right_xz = Vec3::new(-fwd_xz.z, 0.0, fwd_xz.x);

            let hull_et = bevy_to_et_pos(tf.translation);
            let fwd_et = glam::Vec3::new(fwd_xz.x, -fwd_xz.z, 0.0);
            let water_y = if root.destroyed {
                None
            } else {
                probe_boat_water_surface(
                    hull_et,
                    fwd_et,
                    dims,
                    spec.hull_mins.z,
                    spec.hull_maxs.z,
                    clip,
                    egw_volumes,
                )
            };

            let seed = if !wake_state.active.contains_key(&root.entity_num) {
                Some(wake_state.next_seed())
            } else {
                None
            };
            let wake = wake_state
                .active
                .entry(root.entity_num)
                .or_insert_with(|| ActiveBoatWake::new(seed.unwrap_or(1.0)));

            let outcome = wake.track.step_live(
                LiveBoatSample {
                    hull_pos: tf.translation,
                    fwd_xz,
                    right_xz,
                    water_y,
                    dims,
                    destroyed: root.destroyed,
                },
                dt,
            );

            // Amphibious craft plunging off a beach / seaplane ramp into water: trigger a splash.
            if outcome.entered_water
                && let Some(wy) = water_y
            {
                let entry_pos = Vec3::new(
                    tf.translation.x + fwd_xz.x * (dims.bow_x * 0.7),
                    wy,
                    tf.translation.z + fwd_xz.z * (dims.bow_x * 0.7),
                );
                let k = (outcome.vel_xz.length() / dims.ref_water_speed.max(120.0))
                    .clamp(0.45, 1.35);
                if let Some(vfx) = vfx_events.as_deref_mut() {
                    vfx.write(SpawnVfxEvent::WaterSplash {
                        pos: entry_pos,
                        vel: outcome.vel_xz,
                        intensity: k,
                        exit: false,
                        around_viewer: false,
                    });
                }
                if let Some(splashes) = splash_events.as_deref_mut() {
                    let radius = (dims.half_width * (1.2 + 0.6 * k)).clamp(32.0, 140.0);
                    splashes.write(WaterSplashEvent {
                        pos: entry_pos,
                        normal: Vec3::Y,
                        radius: radius * 0.65,
                        duration_sec: 1.1 + 0.4 * k,
                        color: [0.9, 0.95, 1.0, 0.44],
                        style: SplashStyle::Foam,
                        delay_sec: 0.0,
                    });
                    splashes.write(WaterSplashEvent {
                        pos: entry_pos,
                        normal: Vec3::Y,
                        radius,
                        duration_sec: 1.6 + 0.5 * k,
                        color: [0.9, 0.95, 1.0, 0.42],
                        style: SplashStyle::Ripples,
                        delay_sec: 0.0,
                    });
                }
            }

            // Periodic bow-cheek & stern prop-wash sea spray particles for nearby moving boats.
            let horiz_speed = outcome.vel_xz.length();
            let max_dist_sq = WAKE_SPRAY_MAX_DIST * WAKE_SPRAY_MAX_DIST;
            let near_camera = cam_pos
                .is_none_or(|cam| cam.distance_squared(tf.translation) <= max_dist_sq);
            if let Some(wy) = water_y
                && !root.destroyed
                && near_camera
                && horiz_speed >= WAKE_SPRAY_MIN_SPEED
                && let Some(vfx) = vfx_events.as_deref_mut()
            {
                let denom = dims.ref_water_speed.max(120.0);
                let speed_frac = ((horiz_speed - WAKE_SPRAY_MIN_SPEED) / denom).clamp(0.15, 1.0);
                let interval = (0.18 - 0.085 * speed_frac).clamp(0.085, 0.18);
                let bursts =
                    advance_spawn_accumulator(&mut wake.track.spray_accum, dt, interval, 2);
                for _ in 0..bursts {
                    let phase = wake.track.spray_phase;
                    wake.track.spray_phase = (phase + 1) % 3;
                    let (spray_pos, outward, intensity) = match phase {
                        // Port bow cheek spray (only when moving forward).
                        0 if outcome.forward_speed > WAKE_SPRAY_MIN_SPEED * 0.6 => (
                            Vec3::new(
                                tf.translation.x + fwd_xz.x * (dims.bow_x * 0.72)
                                    - right_xz.x * (dims.half_width * 1.02),
                                wy,
                                tf.translation.z + fwd_xz.z * (dims.bow_x * 0.72)
                                    - right_xz.z * (dims.half_width * 1.02),
                            ),
                            (-right_xz - fwd_xz * 0.25).normalize_or(-right_xz),
                            (0.30 + 0.65 * speed_frac) * (dims.half_width / 44.0).clamp(0.65, 1.25),
                        ),
                        // Starboard bow cheek spray (only when moving forward).
                        1 if outcome.forward_speed > WAKE_SPRAY_MIN_SPEED * 0.6 => (
                            Vec3::new(
                                tf.translation.x + fwd_xz.x * (dims.bow_x * 0.72)
                                    + right_xz.x * (dims.half_width * 1.02),
                                wy,
                                tf.translation.z + fwd_xz.z * (dims.bow_x * 0.72)
                                    + right_xz.z * (dims.half_width * 1.02),
                            ),
                            (right_xz - fwd_xz * 0.25).normalize_or(right_xz),
                            (0.30 + 0.65 * speed_frac) * (dims.half_width / 44.0).clamp(0.65, 1.25),
                        ),
                        // Stern propeller rooster-tail spray.
                        _ => (
                            Vec3::new(
                                tf.translation.x + fwd_xz.x * (dims.stern_x - 8.0),
                                wy,
                                tf.translation.z + fwd_xz.z * (dims.stern_x - 8.0),
                            ),
                            -fwd_xz,
                            (0.35 + 0.70 * speed_frac) * (dims.half_width / 44.0).clamp(0.7, 1.3),
                        ),
                    };
                    vfx.write(SpawnVfxEvent::BoatWakeSpray {
                        pos: spray_pos,
                        vel: outcome.vel_xz,
                        outward,
                        intensity,
                    });
                }
            } else {
                wake.track.spray_accum = 0.0;
            }

            sync_wake_visual(
                &mut commands,
                wake,
                &mut wake_state.buffers,
                &mut meshes,
                wake_materials.as_deref_mut(),
                &mut ribbons,
                &lighting,
                bsp,
            );
        }
    }

    // Move wakes of vanished vehicles into `detached` so their trails dissipate smoothly instead
    // of popping out of existence.
    let vanished: Vec<i32> = wake_state
        .active
        .keys()
        .copied()
        .filter(|id| !wake_state.seen.contains(id))
        .collect();
    for id in vanished {
        if let Some(mut wake) = wake_state.active.remove(&id) {
            if wake.track.nodes.is_empty() {
                if let Some(entity) = wake.entity {
                    commands.entity(entity).try_despawn();
                }
            } else {
                wake.track.live_head = None;
                wake_state.detached.push(wake);
            }
        }
    }

    // Advance detached fading wakes and despawn them once their final node expires.
    let mut i = 0;
    while i < wake_state.detached.len() {
        wake_state.detached[i].track.step_detached(dt);
        if wake_state.detached[i].track.is_empty() {
            let expired = wake_state.detached.swap_remove(i);
            if let Some(entity) = expired.entity {
                commands.entity(entity).try_despawn();
            }
            continue;
        }
        sync_wake_visual(
            &mut commands,
            &mut wake_state.detached[i],
            &mut wake_state.buffers,
            &mut meshes,
            wake_materials.as_deref_mut(),
            &mut ribbons,
            &lighting,
            bsp,
        );
        i += 1;
    }
}

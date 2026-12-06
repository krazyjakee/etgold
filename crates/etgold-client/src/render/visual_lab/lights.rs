//! Visual Lab dynamic lights: organic flame flicker, budgeted dynamic
//! point-light shadow casters, and budgeted local volumetric point lights.
//!
//! Shadow casters are chosen among fire/torch [`MapPointLight`]s and high-drama combat lights
//! (explosions, flamethrower, burning tanks, rockets; never muzzle flashes) that are potentially
//! visible from the main camera's BSP PVS cluster and within reach of the viewer, ranked by
//! distance-attenuated intensity, and hard-capped at [`MAX_DYNAMIC_SHADOW_LIGHTS`]. Point-light
//! shadows are independent of the sun's cascaded shadows: only `r_shadowQuality 0`, the Classic
//! preset and `r_expEnabled 0` (via [`VisualLabConfig::effective`]) switch them off.
//!
//! Local volumetric point lights (`r_expVolumetricLocalLights`) independently attach
//! [`VolumetricLight`] to up to [`MAX_VOLUMETRIC_LOCAL_LIGHTS`] PVS-visible, within-reach
//! fire/torch/lamp [`MapPointLight`]s and non-muzzle combat lights, working even on indoor-only
//! and night maps without `q3map_sun` or `r_expDynamicShadows`.
//!
//! Static opaque world geometry casts shadows only through the merged depth-only batches on
//! [`SUN_SHADOW_CASTER_LAYER`], which a point light skips unless that layer is in its
//! own [`RenderLayers`]: a light this system turns into a shadow caster gets that layer added
//! to its own layers, so walls and floors cast its shadow, not just models; the layer is
//! removed again with the shadow.

use bevy::camera::visibility::RenderLayers;
use bevy::light::VolumetricLight;
use bevy::prelude::*;
use etgold_bsp::BspMap;

use super::{CachedEffectiveVisualLab, VisualLabConfig, VisualLabRuntimeAssets};
use crate::render::bsp_loader::{LoadedMapAssets, PvsCluster};
use crate::render::coords::bevy_to_et_pos;
use crate::render::lighting::{MapPointLight, SUN_SHADOW_CASTER_LAYER};
use crate::render::presets::RenderSettings;
use crate::render::sky::SkyPortalCamera;
use crate::vfx::{CombatLightKind, CombatLightPool};

/// Hard cap on simultaneous shadow-casting dynamic/fire point lights.
pub const MAX_DYNAMIC_SHADOW_LIGHTS: usize = 2;

/// Hard cap on simultaneous local volumetric scattering point lights.
const MAX_VOLUMETRIC_LOCAL_LIGHTS: usize = 6;

/// Static fire lights farther than `range * DYNAMIC_SHADOW_REACH` from the viewer never cast
/// dynamic shadows (their lit area cannot reach the view).
const DYNAMIC_SHADOW_REACH: f32 = 1.6;

/// Combat lights outrank static fire lights at equal attenuated intensity.
const COMBAT_SHADOW_PRIORITY: f32 = 1.5;

/// Fire/torch lights get a modest volumetric priority boost over steady lamps at equal intensity.
const FIRE_VOLUMETRIC_PRIORITY: f32 = 1.15;

/// Whether `r_shadowQuality` / the Visual Lab state allow dynamic point-light shadows.
fn dynamic_shadows_allowed(dynamic_shadows: bool, settings: &RenderSettings) -> bool {
    dynamic_shadows && settings.overrides.shadow_quality != Some(0)
}

/// `true` when the ET-space point `et_pos` is potentially visible from `camera_cluster`.
fn point_in_pvs(bsp: Option<&BspMap>, camera_cluster: i32, et_pos: glam::Vec3) -> bool {
    bsp.is_none_or(|bsp| bsp.is_cluster_visible(camera_cluster, bsp.point_cluster(et_pos)))
}

/// Stack-allocated descending top-`K` candidate selector (avoids heap allocations and full sorts
/// for tiny fixed budgets like `MAX_DYNAMIC_SHADOW_LIGHTS = 2`).
struct TopK<const K: usize> {
    items: [(f32, Entity); K],
    len: usize,
}

impl<const K: usize> TopK<K> {
    #[inline]
    fn new() -> Self {
        Self {
            items: [(f32::NEG_INFINITY, Entity::PLACEHOLDER); K],
            len: 0,
        }
    }

    #[inline]
    fn push(&mut self, score: f32, entity: Entity) {
        if K == 0 {
            return;
        }
        if self.len == K && score.total_cmp(&self.items[K - 1].0).is_le() {
            return;
        }
        let mut idx = if self.len < K {
            let i = self.len;
            self.len += 1;
            i
        } else {
            K - 1
        };
        while idx > 0 && score.total_cmp(&self.items[idx - 1].0).is_gt() {
            self.items[idx] = self.items[idx - 1];
            idx -= 1;
        }
        self.items[idx] = (score, entity);
    }

    #[inline]
    fn as_slice(&self) -> &[(f32, Entity)] {
        &self.items[..self.len]
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    fn contains(&self, entity: Entity) -> bool {
        self.as_slice().iter().any(|&(_, e)| e == entity)
    }
}

/// Persistent per-frame state of [`update_visual_lab_lights_system`].
#[derive(Default)]
pub struct VisualLabLightsState {
    was_flicker: bool,
    was_interior_lights: bool,
    shadowed: Vec<Entity>,
    volumetric: Vec<Entity>,
    /// Non-fire map lamps currently casting night lamp shadows (`r_expLampShadows`): they also
    /// light baked surfaces in real time so model shadows show up on the ground.
    lamp_diffuse: Vec<Entity>,
    /// Previous frame's [`Self::lamp_diffuse`] (swapped in, so neither buffer reallocates).
    prev_lamp_diffuse: Vec<Entity>,
    /// [`Self::lamp_diffuse`] changed last frame: map lights must be rescanned once.
    lamp_diffuse_dirty: bool,
}

/// Applies organic flame flicker to fire/torch `MapPointLight`s, enforces a strict
/// shadow-caster budget (`<= MAX_DYNAMIC_SHADOW_LIGHTS`), and manages local volumetric
/// [`VolumetricLight`] point lights (`<= MAX_VOLUMETRIC_LOCAL_LIGHTS`).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_visual_lab_lights_system(
    mut commands: Commands,
    (time, clock): (Res<Time>, Option<Res<crate::render::PresentationClock>>),
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    combat_pool: Option<Res<CombatLightPool>>,
    mut runtime: Option<ResMut<VisualLabRuntimeAssets>>,
    cameras: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut map_lights: Query<(
        Entity,
        &MapPointLight,
        &GlobalTransform,
        &mut PointLight,
        Option<&PvsCluster>,
        Option<&Visibility>,
        Option<&RenderLayers>,
    )>,
    mut combat_lights: Query<&mut PointLight, Without<MapPointLight>>,
    added_map_lights: Query<(), Added<MapPointLight>>,
    light_layers: Query<Option<&RenderLayers>, With<PointLight>>,
    night: Option<Res<crate::render::night::NightLighting>>,
    mut state: Local<VisualLabLightsState>,
) {
    let eff =
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), &config, &settings, &loaded_map);
    let allow_shadows = dynamic_shadows_allowed(eff.dynamic_shadows, &settings);
    // Night street-lamp model shadows (`r_expLampShadows`, night maps only).
    let allow_lamp_shadows =
        dynamic_shadows_allowed(night.as_deref().is_some_and(|n| n.lamp_shadows), &settings);
    let allow_volumetric = eff.volumetric_local_lights;
    let profile = settings.profile();

    let viewer_pos = if allow_shadows || allow_lamp_shadows || allow_volumetric {
        cameras.iter().next().map(|t| t.translation())
    } else {
        None
    };
    let bsp = viewer_pos.and_then(|_| {
        loaded_map
            .bsp
            .as_deref()
            .filter(|_| settings.pvs_culling_enabled)
    });
    let camera_cluster = viewer_pos
        .zip(bsp)
        .map_or(-1, |(pos, b)| b.point_cluster(bevy_to_et_pos(pos)));

    let mut shadow_candidates: TopK<MAX_DYNAMIC_SHADOW_LIGHTS> = TopK::new();
    let mut vol_candidates: TopK<MAX_VOLUMETRIC_LOCAL_LIGHTS> = TopK::new();

    // Fused pass over active combat lights: evaluate `point_in_pvs` at most once per light
    // for both shadow-caster and local volumetric budgets.
    if let Some(viewer_pos) = viewer_pos
        && (allow_shadows || allow_volumetric)
        && let Some(pool) = combat_pool.as_deref()
    {
        for active in pool.active_lights() {
            let Some(ent) = active.entity else {
                continue;
            };
            if active.kind == CombatLightKind::MuzzleFlash
                || !point_in_pvs(bsp, camera_cluster, bevy_to_et_pos(active.pos))
            {
                continue;
            }
            let score = active.priority_score(viewer_pos) * COMBAT_SHADOW_PRIORITY;
            if allow_shadows {
                shadow_candidates.push(score, ent);
            }
            if allow_volumetric {
                vol_candidates.push(score, ent);
            }
        }
    }

    // Fused single pass over `map_lights`: handles flame flicker / restoration,
    // shadow-caster selection, and local volumetric selection without 3 separate
    // query iterations.
    let interior_lights_dirty = eff.interior_lights != state.was_interior_lights
        || (eff.interior_lights && (loaded_map.is_changed() || !added_map_lights.is_empty()));
    let need_map_scan = eff.light_flicker
        || state.was_flicker
        || interior_lights_dirty
        || !state.lamp_diffuse.is_empty()
        || state.lamp_diffuse_dirty
        || (viewer_pos.is_some() && (allow_shadows || allow_lamp_shadows || allow_volumetric));
    if need_map_scan {
        let t = crate::render::PresentationClock::resolve_elapsed_secs(clock.as_deref(), &time);
        let reach_sq_mul = DYNAMIC_SHADOW_REACH * DYNAMIC_SHADOW_REACH;
        for (ent, meta, tf, mut light, pvs, vis, layers) in &mut map_lights {
            let in_budget = meta.budget_rank < profile.max_point_lights;
            // `PvsCullByLayers` map lights stay `Visibility::Inherited` and clear `RenderLayers`
            // to `RenderLayers::none()` when outside every active view's PVS.
            let hidden = matches!(vis, Some(Visibility::Hidden))
                || layers.is_some_and(|l| *l == RenderLayers::none());

            // 0. Optional real-time warm interior diffuse spill onto lightmapped walls/steps, and
            //    real-time diffuse of shadow-casting night lamps so model shadows land on the
            //    baked ground (intensity trimmed since the pool is already baked).
            let want_interior = eff.interior_lights && in_budget;
            let want_diffuse = want_interior || state.lamp_diffuse.contains(&ent);
            let target_intensity = if want_interior {
                meta.base_intensity * 0.85
            } else if want_diffuse {
                meta.base_intensity * 0.55
            } else {
                meta.base_intensity
            };
            if light.affects_lightmapped_mesh_diffuse != want_diffuse
                || ((!eff.light_flicker || !meta.is_fire)
                    && (light.intensity - target_intensity).abs() > 1.0)
            {
                light.affects_lightmapped_mesh_diffuse = want_diffuse;
                if !eff.light_flicker || !meta.is_fire {
                    light.intensity = target_intensity;
                }
            }

            // 1. Flame/torch organic flicker: only visible, in-budget `is_fire` lights are
            //    modulated so hidden/PVS-culled/over-budget lights avoid per-frame `PointLight`
            //    change churn.
            if eff.light_flicker {
                if meta.is_fire && in_budget && !hidden {
                    let p = meta.flicker_phase;
                    let wave = 1.0
                        + 0.09 * (t * 7.3 + p).sin()
                        + 0.05 * (t * 13.7 + p * 1.7).sin()
                        + 0.03 * (t * 23.1 + p * 0.6).cos();
                    let scale = wave.clamp(0.82, 1.18);
                    light.intensity = meta.base_intensity * scale;
                    let base = meta.base_color.to_srgba();
                    let warm_shift = ((scale - 1.0) * 0.18).clamp(-0.04, 0.04);
                    light.color = Color::srgb(
                        (base.red + warm_shift).clamp(0.0, 1.0),
                        (base.green + warm_shift * 0.5).clamp(0.0, 1.0),
                        base.blue,
                    );
                }
            } else if state.was_flicker && meta.is_fire {
                if light.intensity != meta.base_intensity {
                    light.intensity = meta.base_intensity;
                }
                if light.color != meta.base_color {
                    light.color = meta.base_color;
                }
            }

            // 2 & 3. Budgeted dynamic shadow casters & local volumetric candidates.
            let Some(viewer_pos) = viewer_pos else {
                continue;
            };
            if !in_budget {
                continue;
            }
            let want_shadow =
                (allow_shadows && meta.is_fire) || (allow_lamp_shadows && !meta.is_fire);
            let want_vol = allow_volumetric && !hidden;
            if !want_shadow && !want_vol {
                continue;
            }
            if let (Some(bsp), Some(pvs)) = (bsp, pvs)
                && !pvs.is_visible_from(bsp, camera_cluster)
            {
                continue;
            }
            let dist_sq = tf.translation().distance_squared(viewer_pos);
            let range_sq = (light.range * light.range).max(1.0);
            if dist_sq > range_sq * reach_sq_mul {
                continue;
            }
            let atten = 1.0 / (1.0 + dist_sq / range_sq);
            if want_shadow {
                shadow_candidates.push(meta.base_intensity * atten, ent);
            }
            if want_vol {
                let fire_boost = if meta.is_fire {
                    FIRE_VOLUMETRIC_PRIORITY
                } else {
                    1.0
                };
                vol_candidates.push(meta.base_intensity * fire_boost * atten, ent);
            }
        }
        state.was_flicker = eff.light_flicker;
        state.was_interior_lights = eff.interior_lights;
        state.lamp_diffuse_dirty = false;
    }

    let state = &mut *state;

    // 2. Apply dynamic point-light shadow casters (hard cap MAX_DYNAMIC_SHADOW_LIGHTS).
    if !state.shadowed.is_empty() || !shadow_candidates.is_empty() {
        let caster_layer = RenderLayers::layer(SUN_SHADOW_CASTER_LAYER);
        let mut set_shadows = |ent: Entity, on: bool| {
            let light = if let Ok((_, _, _, light, _, _, _)) = map_lights.get_mut(ent) {
                Some(light)
            } else {
                combat_lights.get_mut(ent).ok()
            };
            if let Some(mut light) = light
                && light.shadow_maps_enabled != on
            {
                light.shadow_maps_enabled = on;
            }
            // The merged world shadow casters live on the sun's caster layer only: add it to the
            // light's own layers (map lights keep their per-view PVS layers) while it casts.
            // Checked every frame, since the PVS system may rewrite a map light's layers; avoid
            // cloning `RenderLayers` when the bit is already in the desired state.
            if let Ok(current) = light_layers.get(ent) {
                let has_caster_layer = current.is_some_and(|l| l.intersects(&caster_layer));
                if on && !has_caster_layer {
                    let updated = current
                        .cloned()
                        .unwrap_or_default()
                        .with(SUN_SHADOW_CASTER_LAYER);
                    commands.entity(ent).try_insert(updated);
                } else if !on && has_caster_layer {
                    let updated = current
                        .cloned()
                        .unwrap_or_default()
                        .without(SUN_SHADOW_CASTER_LAYER);
                    commands.entity(ent).try_insert(updated);
                }
            }
        };
        // Only lights this system switched on are ever switched off (other shadow owners untouched).
        for &ent in &state.shadowed {
            if !shadow_candidates.contains(ent) {
                set_shadows(ent, false);
            }
        }
        state.shadowed.clear();
        for &(_, ent) in shadow_candidates.as_slice() {
            set_shadows(ent, true);
            state.shadowed.push(ent);
        }
    }

    // 2b. Night lamp shadows: shadow-casting non-fire map lamps light baked surfaces next frame.
    std::mem::swap(&mut state.lamp_diffuse, &mut state.prev_lamp_diffuse);
    state.lamp_diffuse.clear();
    if allow_lamp_shadows {
        for &ent in &state.shadowed {
            if map_lights.get(ent).is_ok_and(|(_, meta, ..)| !meta.is_fire) {
                state.lamp_diffuse.push(ent);
            }
        }
    }
    if state.prev_lamp_diffuse != state.lamp_diffuse {
        state.lamp_diffuse_dirty = true;
    }

    // 3. Apply budgeted local volumetric point lights (hard cap MAX_VOLUMETRIC_LOCAL_LIGHTS).
    if !state.volumetric.is_empty() || !vol_candidates.is_empty() {
        for &ent in &state.volumetric {
            if !vol_candidates.contains(ent) {
                commands.entity(ent).try_remove::<VolumetricLight>();
            }
        }
        for &(_, ent) in vol_candidates.as_slice() {
            if !state.volumetric.contains(&ent) {
                commands.entity(ent).try_insert(VolumetricLight);
            }
        }
        state.volumetric.clear();
        state
            .volumetric
            .extend(vol_candidates.as_slice().iter().map(|&(_, e)| e));
    }

    let active_volumetric = state.volumetric.len();
    if runtime
        .as_deref()
        .is_some_and(|rt| rt.volumetric_local_lights_active != active_volumetric)
        && let Some(rt) = runtime.as_deref_mut()
    {
        rt.volumetric_local_lights_active = active_volumetric;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspHeader, BspLeaf, BspNode, BspPlane, BspVisData, LUMP_COUNT,
        LightGrid, LumpDirEntry,
    };

    use super::*;
    use crate::render::presets::VisualPreset;
    use crate::vfx::{AllocationOutcome, SpawnCombatLightEvent};

    /// Two-cluster map split at ET `x = 0`: `+X` = cluster 0 (sees only itself), `-X` =
    /// cluster 1 (sees both).
    fn two_cluster_map() -> BspMap {
        let leaf = |cluster: i32, mins: [i32; 3], maxs: [i32; 3]| BspLeaf {
            cluster,
            area: 0,
            mins,
            maxs,
            first_leaf_face: 0,
            num_leaf_faces: 0,
            first_leaf_brush: 0,
            num_leaf_brushes: 0,
        };
        BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: Vec::new(),
            planes: vec![BspPlane {
                normal: glam::Vec3::X,
                dist: 0.0,
            }],
            nodes: vec![BspNode {
                plane: 0,
                children: [-1, -2],
                mins: [-4096, -4096, -4096],
                maxs: [4096, 4096, 4096],
            }],
            leaves: vec![
                leaf(0, [0, -4096, -4096], [4096, 4096, 4096]),
                leaf(1, [-4096, -4096, -4096], [0, 4096, 4096]),
            ],
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models: Vec::new(),
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid {
                origin: glam::Vec3::ZERO,
                cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
                bounds: [0, 0, 0],
                cells: Vec::new(),
            },
            vis_data: BspVisData {
                num_vecs: 2,
                vec_size: 1,
                vecs: vec![0b01, 0b11],
            },
        }
    }

    fn lights_app() -> App {
        let mut app = App::new();
        app.init_resource::<Time>()
            .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
            .init_resource::<LoadedMapAssets>()
            .init_resource::<CombatLightPool>()
            .insert_resource(VisualLabConfig {
                enabled: true,
                light_flicker: true,
                dynamic_shadows: true,
                interior_lights: false,
                ..Default::default()
            })
            .add_systems(Update, update_visual_lab_lights_system);
        app
    }

    fn spawn_map_light(app: &mut App, rank: usize, is_fire: bool, pos: Vec3) -> Entity {
        let et = bevy_to_et_pos(pos);
        let cluster = if et.x >= 0.0 { 0 } else { 1 };
        app.world_mut()
            .spawn((
                MapPointLight {
                    budget_rank: rank,
                    static_rank: rank,
                    is_fire,
                    base_intensity: 400_000.0,
                    base_color: Color::srgb(1.0, 0.7, 0.4),
                    flicker_phase: rank as f32 * 0.7,
                },
                PointLight {
                    color: Color::srgb(1.0, 0.7, 0.4),
                    intensity: 400_000.0,
                    range: 400.0,
                    ..default()
                },
                GlobalTransform::from_translation(pos),
                PvsCluster::single(cluster),
            ))
            .id()
    }

    fn spawn_combat_light(app: &mut App, kind: CombatLightKind, pos: Vec3) -> Entity {
        let ent = app.world_mut().spawn(PointLight::default()).id();
        let mut pool = app.world_mut().resource_mut::<CombatLightPool>();
        let req = SpawnCombatLightEvent {
            pos,
            color: Color::WHITE,
            intensity: 2_000_000.0,
            range: 500.0,
            duration_sec: 5.0,
            kind,
        };
        if let AllocationOutcome::Allocated { id, .. } = pool.try_allocate(req, Vec3::ZERO) {
            pool.attach_entity(id, ent);
        }
        ent
    }

    fn shadow_casters(app: &mut App) -> Vec<Entity> {
        let mut q = app.world_mut().query::<(Entity, &PointLight)>();
        q.iter(app.world())
            .filter(|(_, l)| l.shadow_maps_enabled)
            .map(|(e, _)| e)
            .collect()
    }

    fn advance(app: &mut App, secs: f32) {
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_secs_f32(secs));
        app.update();
    }

    #[test]
    fn flicker_only_modulates_fire_lights_and_restores_them_when_off() {
        let mut app = lights_app();
        app.world_mut()
            .spawn((Camera3d::default(), GlobalTransform::IDENTITY));
        let torch = spawn_map_light(&mut app, 0, true, Vec3::new(50.0, 0.0, 0.0));
        let lamp = spawn_map_light(&mut app, 1, false, Vec3::new(60.0, 0.0, 0.0));

        let mut torch_values = Vec::new();
        for i in 0..6 {
            advance(&mut app, 0.11 + i as f32 * 0.03);
            let w = app.world();
            let lamp_light = w.get::<PointLight>(lamp).unwrap();
            assert_eq!(lamp_light.intensity, 400_000.0, "steady lamp flickered");
            assert_eq!(lamp_light.color, Color::srgb(1.0, 0.7, 0.4));
            let t = w.get::<PointLight>(torch).unwrap().intensity;
            assert!((400_000.0 * 0.82..=400_000.0 * 1.18).contains(&t));
            torch_values.push(t);
        }
        assert!(
            torch_values.windows(2).any(|w| (w[0] - w[1]).abs() > 1.0),
            "fire light never flickered: {torch_values:?}"
        );

        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .light_flicker = false;
        advance(&mut app, 0.2);
        let torch_light = app.world().get::<PointLight>(torch).unwrap();
        assert_eq!(torch_light.intensity, 400_000.0);
        assert_eq!(torch_light.color, Color::srgb(1.0, 0.7, 0.4));
    }

    #[test]
    fn stress_over_64_lights_never_exceeds_the_shadow_caster_cap() {
        let mut app = lights_app();
        app.world_mut()
            .spawn((Camera3d::default(), GlobalTransform::IDENTITY));
        // 96 static lights (two thirds fire) scattered around the viewer + combat lights.
        for i in 0..96 {
            let a = i as f32 * 0.41;
            let pos = Vec3::new(a.cos() * (40.0 + i as f32), 0.0, a.sin() * 60.0);
            spawn_map_light(&mut app, i % 40, i % 3 != 0, pos);
        }
        let mut combat = Vec::new();
        for i in 0..8 {
            let kind = if i % 2 == 0 {
                CombatLightKind::Explosion
            } else {
                CombatLightKind::MuzzleFlash
            };
            combat.push((
                kind,
                spawn_combat_light(&mut app, kind, Vec3::new(i as f32 * 30.0, 10.0, 0.0)),
            ));
        }
        for frame in 0..10 {
            advance(&mut app, 0.016);
            let casters = shadow_casters(&mut app);
            assert!(
                !casters.is_empty() && casters.len() <= MAX_DYNAMIC_SHADOW_LIGHTS,
                "frame {frame}: {} shadow casters",
                casters.len()
            );
            for (kind, ent) in &combat {
                if *kind == CombatLightKind::MuzzleFlash {
                    assert!(!casters.contains(ent), "muzzle flash cast a shadow");
                }
            }
        }

        // Every caster also sees the merged world shadow casters (sun caster layer).
        for ent in shadow_casters(&mut app) {
            let layers = app.world().get::<RenderLayers>(ent);
            assert!(
                layers.is_some_and(|l| l.intersects(&RenderLayers::layer(
                    crate::render::lighting::SUN_SHADOW_CASTER_LAYER
                )) && l.intersects(&RenderLayers::layer(0))),
                "shadow caster without the world caster layer: {layers:?}"
            );
        }

        // `r_shadowQuality 0` switches every caster this system enabled back off.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .shadow_quality = Some(0);
        advance(&mut app, 0.016);
        assert!(shadow_casters(&mut app).is_empty());
        let mut layered = app.world_mut().query::<&RenderLayers>();
        let caster = RenderLayers::layer(crate::render::lighting::SUN_SHADOW_CASTER_LAYER);
        assert!(
            layered.iter(app.world()).all(|l| !l.intersects(&caster)),
            "world caster layer left on lights whose shadows were switched off"
        );
    }

    #[test]
    fn shadow_casters_follow_pvs_and_respect_shadow_quality_and_classic() {
        let mut app = lights_app();
        app.world_mut().resource_mut::<LoadedMapAssets>().bsp = Some(Arc::new(two_cluster_map()));
        // Viewer in ET +X (cluster 0, sees only cluster 0). Bevy x == ET x.
        let cam = app
            .world_mut()
            .spawn((
                Camera3d::default(),
                GlobalTransform::from_translation(Vec3::new(100.0, 0.0, 0.0)),
            ))
            .id();
        // Brightest/closest fire light is behind the vis boundary (cluster 1).
        let hidden = spawn_map_light(&mut app, 0, true, Vec3::new(-10.0, 0.0, 0.0));
        let visible_a = spawn_map_light(&mut app, 1, true, Vec3::new(200.0, 0.0, 0.0));
        let visible_b = spawn_map_light(&mut app, 2, true, Vec3::new(300.0, 0.0, 0.0));
        advance(&mut app, 0.016);
        let casters = shadow_casters(&mut app);
        assert!(!casters.contains(&hidden), "PVS-hidden light cast a shadow");
        assert!(casters.contains(&visible_a) && casters.contains(&visible_b));

        // Moving into cluster 1 (sees both) makes the near light the top caster.
        app.world_mut()
            .entity_mut(cam)
            .insert(GlobalTransform::from_translation(Vec3::new(
                -20.0, 0.0, 0.0,
            )));
        advance(&mut app, 0.016);
        let casters = shadow_casters(&mut app);
        assert!(casters.contains(&hidden));
        assert!(casters.len() <= MAX_DYNAMIC_SHADOW_LIGHTS);

        // Only `r_shadowQuality 0` gates point shadows (not the sun's cascade state).
        let mut settings = app.world_mut().resource_mut::<RenderSettings>();
        settings.overrides.shadow_quality = None;
        assert!(dynamic_shadows_allowed(true, &settings));
        settings.overrides.shadow_quality = Some(0);
        assert!(!dynamic_shadows_allowed(true, &settings));

        // Classic bypasses the Visual Lab entirely.
        settings.overrides.shadow_quality = None;
        settings.preset = VisualPreset::Classic;
        advance(&mut app, 0.016);
        assert!(shadow_casters(&mut app).is_empty());
    }

    #[test]
    fn hidden_and_over_budget_fire_lights_skip_flicker_mutations() {
        let mut app = lights_app();
        // Budget rank 999 is beyond Enhanced's max_point_lights budget.
        let over_budget = spawn_map_light(&mut app, 999, true, Vec3::ZERO);
        // Budget rank 0 but hidden by PVS / visibility.
        let hidden = spawn_map_light(&mut app, 0, true, Vec3::new(10.0, 0.0, 0.0));
        app.world_mut()
            .entity_mut(hidden)
            .insert(Visibility::Hidden);
        // Budget rank 0, `Visibility::Inherited`, but PVS-culled via `RenderLayers::none()`
        // (`PvsCullByLayers`).
        let layer_culled = spawn_map_light(&mut app, 0, true, Vec3::new(15.0, 0.0, 0.0));
        app.world_mut()
            .entity_mut(layer_culled)
            .insert((Visibility::Inherited, RenderLayers::none()));
        // Active visible fire light within budget.
        let active = spawn_map_light(&mut app, 1, true, Vec3::new(20.0, 0.0, 0.0));

        // First tick stabilizes baseline state; second tick advances time so flicker changes.
        advance(&mut app, 0.016);
        let over_intensity_before = app
            .world()
            .get::<PointLight>(over_budget)
            .unwrap()
            .intensity;
        let hidden_intensity_before = app.world().get::<PointLight>(hidden).unwrap().intensity;
        let culled_intensity_before = app
            .world()
            .get::<PointLight>(layer_culled)
            .unwrap()
            .intensity;
        let active_intensity_before = app.world().get::<PointLight>(active).unwrap().intensity;

        advance(&mut app, 0.25);
        assert_eq!(
            app.world()
                .get::<PointLight>(over_budget)
                .unwrap()
                .intensity,
            over_intensity_before,
            "over-budget fire light should not flicker per frame"
        );
        assert_eq!(
            app.world().get::<PointLight>(hidden).unwrap().intensity,
            hidden_intensity_before,
            "hidden fire light should not flicker per frame"
        );
        assert_eq!(
            app.world()
                .get::<PointLight>(layer_culled)
                .unwrap()
                .intensity,
            culled_intensity_before,
            "PVS-culled RenderLayers::none() fire light should not flicker per frame"
        );
        assert_ne!(
            app.world().get::<PointLight>(active).unwrap().intensity,
            active_intensity_before,
            "visible in-budget fire light should still flicker"
        );
    }

    fn volumetric_lights(app: &mut App) -> Vec<Entity> {
        let mut q = app
            .world_mut()
            .query_filtered::<Entity, (With<PointLight>, With<VolumetricLight>)>();
        q.iter(app.world()).collect()
    }

    #[test]
    fn volumetric_local_lights_respect_pvs_budget_and_classic_without_sun_or_shadows() {
        let mut app = lights_app();
        app.init_resource::<VisualLabRuntimeAssets>();
        app.world_mut().resource_mut::<LoadedMapAssets>().bsp = Some(Arc::new(two_cluster_map()));
        {
            let mut cfg = app.world_mut().resource_mut::<VisualLabConfig>();
            cfg.dynamic_shadows = false;
            cfg.volumetric_local_lights = true;
        }
        // Indoor map without sun (`has_sun == false`), shadows off (`r_shadowQuality 0`).
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .shadow_quality = Some(0);
        let cam = app
            .world_mut()
            .spawn((
                Camera3d::default(),
                GlobalTransform::from_translation(Vec3::new(100.0, 0.0, 0.0)),
            ))
            .id();

        // Cluster 1 (hidden from cluster 0), cluster 0 fire torch, cluster 0 steady lamps up to
        // MAX_VOLUMETRIC_LOCAL_LIGHTS, one lower-ranked far lamp, and a muzzle flash (never
        // eligible for VolumetricLight).
        let hidden = spawn_map_light(&mut app, 0, true, Vec3::new(-10.0, 0.0, 0.0));
        let torch = spawn_map_light(&mut app, 1, true, Vec3::new(140.0, 0.0, 0.0));
        let lamp = spawn_map_light(&mut app, 2, false, Vec3::new(180.0, 0.0, 0.0));
        let mut filler_lamps = Vec::new();
        for idx in 2..MAX_VOLUMETRIC_LOCAL_LIGHTS {
            filler_lamps.push(spawn_map_light(
                &mut app,
                idx + 1,
                false,
                Vec3::new(190.0 + idx as f32 * 20.0, 0.0, 0.0),
            ));
        }
        let lowest_active = *filler_lamps.last().unwrap_or(&lamp);
        let far_lamp = spawn_map_light(
            &mut app,
            MAX_VOLUMETRIC_LOCAL_LIGHTS + 1,
            false,
            Vec3::new(420.0, 0.0, 0.0),
        );
        let muzzle = spawn_combat_light(
            &mut app,
            CombatLightKind::MuzzleFlash,
            Vec3::new(110.0, 0.0, 0.0),
        );

        advance(&mut app, 0.016);
        let vols = volumetric_lights(&mut app);
        assert_eq!(vols.len(), MAX_VOLUMETRIC_LOCAL_LIGHTS);
        assert!(vols.contains(&torch) && vols.contains(&lamp));
        assert!(
            !vols.contains(&hidden),
            "PVS-hidden light got VolumetricLight"
        );
        assert!(!vols.contains(&far_lamp), "lower-ranked light exceeded cap");
        assert!(!vols.contains(&muzzle), "muzzle flash got VolumetricLight");
        assert_eq!(
            app.world()
                .resource::<VisualLabRuntimeAssets>()
                .volumetric_local_lights_active,
            MAX_VOLUMETRIC_LOCAL_LIGHTS
        );
        // Independent of r_expDynamicShadows: no shadow casters were turned on.
        assert!(shadow_casters(&mut app).is_empty());

        // Explosion combat light outranks the lowest-ranked steady lamp and swaps cleanly.
        let explosion = spawn_combat_light(
            &mut app,
            CombatLightKind::Explosion,
            Vec3::new(120.0, 0.0, 0.0),
        );
        advance(&mut app, 0.016);
        let vols = volumetric_lights(&mut app);
        assert_eq!(vols.len(), MAX_VOLUMETRIC_LOCAL_LIGHTS);
        assert!(vols.contains(&explosion));
        assert!(
            !vols.contains(&lowest_active),
            "deselected lamp kept VolumetricLight"
        );

        // Moving to cluster 1 (sees both) promotes the close hidden torch.
        app.world_mut()
            .entity_mut(cam)
            .insert(GlobalTransform::from_translation(Vec3::new(
                -15.0, 0.0, 0.0,
            )));
        advance(&mut app, 0.016);
        let vols = volumetric_lights(&mut app);
        assert!(vols.contains(&hidden));
        assert!(vols.len() <= MAX_VOLUMETRIC_LOCAL_LIGHTS);

        // Toggling off removes VolumetricLight from every light and resets runtime count.
        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .volumetric_local_lights = false;
        advance(&mut app, 0.016);
        assert!(volumetric_lights(&mut app).is_empty());
        assert_eq!(
            app.world()
                .resource::<VisualLabRuntimeAssets>()
                .volumetric_local_lights_active,
            0
        );

        // Re-enable, then Classic preset tears everything down cleanly.
        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .volumetric_local_lights = true;
        advance(&mut app, 0.016);
        assert!(!volumetric_lights(&mut app).is_empty());
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        advance(&mut app, 0.016);
        assert!(volumetric_lights(&mut app).is_empty());
        assert_eq!(
            app.world()
                .resource::<VisualLabRuntimeAssets>()
                .volumetric_local_lights_active,
            0
        );
    }

    #[test]
    fn interior_lights_enables_bunker_lamp_diffuse_spill_and_restores_when_off() {
        let mut app = lights_app();
        app.world_mut()
            .spawn((Camera3d::default(), GlobalTransform::IDENTITY));
        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .interior_lights = true;
        let lamp = spawn_map_light(&mut app, 0, false, Vec3::new(60.0, 0.0, 0.0));

        advance(&mut app, 0.016);
        let l = app.world().get::<PointLight>(lamp).unwrap();
        assert!(l.affects_lightmapped_mesh_diffuse);
        assert!((l.intensity - 400_000.0 * 0.85).abs() < 1.0);

        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .interior_lights = false;
        advance(&mut app, 0.016);
        let l = app.world().get::<PointLight>(lamp).unwrap();
        assert!(!l.affects_lightmapped_mesh_diffuse);
        assert!((l.intensity - 400_000.0).abs() < 1.0);
    }
}

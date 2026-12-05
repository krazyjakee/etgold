//! Runtime `EPV1` interior lighting probes for ETGold World (`.egw`) maps (#154).
//!
//! Loads optional baked [`EgwProbeGrid`] payloads (`maps/<map>/probes.epv1` or
//! `manifest.probe_volume.probe_data_path`) and drives:
//! - Smooth outdoor-to-interior [`GlobalAmbientLight`] transitions as the camera enters or leaves
//!   enclosed `.glb` buildings, bunkers, and tunnels (also shading interior walls, props, and
//!   first-person viewmodels).
//! - Per-entity volumetric interior lighting for dynamic [`LightgridLit`] actors (characters,
//!   pickups, vehicles) and sheltered [`EgwProbeLit`] static interior props via the shared
//!   [`ModelMaterialCache`] instanced lightgrid table (`MeshTag`) and flat tint variants.

use std::collections::HashMap;

use bevy::mesh::MeshTag;
use bevy::prelude::*;
use etgold_bsp::{EgwManifest, EgwProbeCell, EgwProbeGrid, EgwSunLight};

use super::spawn::sanitize_linear_rgb;
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_normal};
use crate::render::lighting::{LightgridLit, LightgridTemplate, quantize_lightgrid_color};
use crate::render::material::{
    LightgridVariantKey, ModelMaterialCache, Q3EnhancedMaterial, Q3MaterialAnimations,
};
use crate::render::models::ModelMaterial;
use crate::render::presets::RenderSettings;

/// Minimum fraction of outdoor sky ambient retained inside fully enclosed (`sky_visibility = 0`)
/// interiors so unlit bunkers feel authentically dark while remaining readable.
pub const EGW_INTERIOR_MIN_AMBIENT_FACTOR: f32 = 0.14;

/// Scale converting linear baked probe irradiance into Bevy [`GlobalAmbientLight::brightness`]
/// relative to the active preset's outdoor ambient brightness.
pub const EGW_PROBE_IRRADIANCE_FILL_SCALE: f32 = 0.45;

/// Sky-visibility ceiling below which a static `.egw` prop is considered sheltered and opted into
/// per-prop interior probe lighting (`EgwProbeLit`), leaving outdoor props in untouched batches.
pub const EGW_PROBE_SHELTER_THRESHOLD: f32 = 0.95;

/// Minimum sRGB floor applied to probe-lit dynamic entities, matching `LIGHTGRID_MIN_FLOOR`.
pub const EGW_PROBE_ENTITY_MIN_FLOOR: f32 = 0.22;

/// Hull midpoint offset (Quake units along +Z) matching W:ET `R_SetupEntityLighting` so
/// ground-anchored entities sample interior probes at chest height rather than floor voxels.
const ENTITY_PROBE_Z_OFFSET: f32 = 32.0;

/// Frames between dead-entity cleanup sweeps of the dynamic probe cache.
const PROBE_CACHE_RECLAIM_FRAMES: u32 = 256;

/// Marker on sheltered static `.egw` prop roots opted into runtime `EPV1` interior probe shading
/// (#154).
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct EgwProbeLit;

/// Loaded `EPV1` interior lighting probe grid and outdoor reference lighting for the active
/// `.egw` world (#154).
#[derive(Resource, Debug)]
pub struct EgwProbeGridState {
    /// Decoded `EPV1` probe grid, if the current `.egw` map provides one.
    pub grid: Option<EgwProbeGrid>,
    /// Outdoor sky ambient colour configured by `apply_egw_sun_light`.
    pub outdoor_ambient_color: Color,
    /// Outdoor sky ambient brightness configured by `apply_egw_sun_light`.
    pub outdoor_ambient_brightness: f32,
    /// Normalized incoming sun direction in native id Tech 3 Z-up space.
    pub outdoor_sun_direction_et: Vec3,
    /// Linear outdoor sun colour (`0..=1`) scaled by sun intensity.
    pub outdoor_sun_color: Vec3,
}

impl Default for EgwProbeGridState {
    fn default() -> Self {
        let default_sun = EgwSunLight::default();
        let ac = default_sun.ambient;
        let sc = default_sun.color;
        Self {
            grid: None,
            outdoor_ambient_color: Color::linear_rgb(ac[0], ac[1], ac[2]),
            outdoor_ambient_brightness: RenderSettings::default().profile().ambient_brightness,
            outdoor_sun_direction_et: Vec3::from_array(default_sun.direction).normalize(),
            outdoor_sun_color: Vec3::from_array(sc),
        }
    }
}

impl EgwProbeGridState {
    /// Activate a loaded `EPV1` probe grid with the world's outdoor sun and ambient reference.
    pub fn set(&mut self, grid: EgwProbeGrid, sun: &EgwSunLight, ambient_brightness: f32) {
        let defaults = EgwSunLight::default();
        let ac = sanitize_linear_rgb(sun.ambient, defaults.ambient);
        let sc = sanitize_linear_rgb(sun.color, defaults.color);
        let intensity = if sun.intensity.is_finite() && sun.intensity >= 0.0 {
            sun.intensity.clamp(0.0, 2.0)
        } else {
            defaults.intensity
        };
        let raw_dir = Vec3::from_array(sun.direction);
        let sun_dir = if raw_dir.is_finite() && raw_dir.length_squared() > 1e-12 {
            raw_dir.normalize()
        } else {
            Vec3::from_array(defaults.direction).normalize()
        };
        self.grid = Some(grid);
        self.outdoor_ambient_color = Color::linear_rgb(ac[0], ac[1], ac[2]);
        self.outdoor_ambient_brightness = if ambient_brightness.is_finite() {
            ambient_brightness.max(0.0)
        } else {
            RenderSettings::default().profile().ambient_brightness
        };
        self.outdoor_sun_direction_et = sun_dir;
        self.outdoor_sun_color = Vec3::from_array(sc) * intensity.clamp(0.25, 1.5);
    }

    /// Clear the active probe grid (map unload or classic BSP load).
    pub fn clear(&mut self) {
        self.grid = None;
    }

    /// Trilinearly sample the loaded probe grid at native id Tech 3 Z-up `world_pos_et`, fading
    /// smoothly back to open outdoor sky outside the probe volume bounds.
    #[must_use]
    pub fn sample_et(&self, world_pos_et: Vec3) -> Option<EgwProbeCell> {
        let grid = self.grid.as_ref()?;
        Some(sample_probe_grid_et(grid, world_pos_et))
    }
}

/// Load the optional `EPV1` probe grid referenced by `manifest.probe_volume.probe_data_path` (or
/// the canonical `maps/<map_name>/probes.epv1` sidecar when present in `vfs`) (#154).
///
/// Missing files return `None` silently; corrupt payloads log a warning and degrade cleanly.
#[must_use]
pub fn load_egw_probe_grid(
    vfs: &etgold_vfs::Vfs,
    manifest: &EgwManifest,
    map_name: &str,
) -> Option<EgwProbeGrid> {
    let explicit = manifest
        .probe_volume
        .as_ref()
        .and_then(|pv| pv.probe_data_path.as_deref())
        .map(str::trim)
        .filter(|p| !p.is_empty());
    let canonical = EgwProbeGrid::vfs_path(map_name);
    let path = match explicit {
        Some(p) if vfs.exists(p) => p,
        Some(p) => {
            tracing::warn!(
                map = %map_name,
                path = %p,
                "EPV1 probe grid referenced by manifest is missing from VFS"
            );
            if vfs.exists(&canonical) {
                canonical.as_str()
            } else {
                return None;
            }
        }
        None if vfs.exists(&canonical) => canonical.as_str(),
        None => return None,
    };

    match EgwProbeGrid::load_from_vfs(vfs, path) {
        Ok(grid) => {
            tracing::info!(
                map = %map_name,
                path = %path,
                dims = ?grid.dims,
                cells = grid.cells.len(),
                "loaded EPV1 interior lighting probe grid"
            );
            Some(grid)
        }
        Err(err) => {
            tracing::warn!(
                map = %map_name,
                path = %path,
                %err,
                "ignoring invalid EPV1 interior lighting probe grid"
            );
            None
        }
    }
}

/// Trilinearly sample `grid` at native id Tech 3 Z-up `world_pos_et`, smoothly blending back to
/// open outdoor sky (`sky_visibility = 1.0`, zero local irradiance) within one cell span outside
/// `grid.mins..grid.maxs` so localized bunker volumes never darken the rest of an open world.
#[must_use]
pub fn sample_probe_grid_et(grid: &EgwProbeGrid, world_pos_et: Vec3) -> EgwProbeCell {
    if grid.cells.is_empty() || !world_pos_et.is_finite() {
        return EgwProbeCell::default();
    }
    let dx = (grid.mins[0] - world_pos_et.x)
        .max(world_pos_et.x - grid.maxs[0])
        .max(0.0);
    let dy = (grid.mins[1] - world_pos_et.y)
        .max(world_pos_et.y - grid.maxs[1])
        .max(0.0);
    let dz = (grid.mins[2] - world_pos_et.z)
        .max(world_pos_et.z - grid.maxs[2])
        .max(0.0);
    let outside_dist = Vec3::new(dx, dy, dz).length();
    let fade_span = grid.cell_size[0]
        .max(grid.cell_size[1])
        .max(grid.cell_size[2])
        .max(1.0);
    if outside_dist >= fade_span {
        return EgwProbeCell::default();
    }
    let raw = grid.sample(world_pos_et);
    if outside_dist <= 0.0 {
        return raw;
    }
    let t = (outside_dist / fade_span).clamp(0.0, 1.0);
    let keep = 1.0 - t;
    EgwProbeCell {
        sky_visibility: (raw.sky_visibility * keep + t).clamp(0.0, 1.0),
        irradiance: [
            (raw.irradiance[0] * keep).max(0.0),
            (raw.irradiance[1] * keep).max(0.0),
            (raw.irradiance[2] * keep).max(0.0),
        ],
    }
}

/// Returns `true` when `world_pos_et` lies in a sheltered or locally lit interior probe cell.
#[must_use]
pub fn is_position_sheltered_or_lit(grid: &EgwProbeGrid, world_pos_et: Vec3) -> bool {
    let sample = sample_probe_grid_et(grid, world_pos_et);
    let max_irr = sample.irradiance[0]
        .max(sample.irradiance[1])
        .max(sample.irradiance[2]);
    sample.sky_visibility < EGW_PROBE_SHELTER_THRESHOLD || max_irr > 0.01
}

/// Modulate outdoor [`GlobalAmbientLight`] `(color, brightness)` by an `EPV1` probe sample:
/// - Full open sky (`sky_visibility == 1.0`, zero irradiance) returns the outdoor ambient
///   unchanged.
/// - Enclosed interiors (`sky_visibility -> 0.0`) attenuate outdoor sky fill down to
///   [`EGW_INTERIOR_MIN_AMBIENT_FACTOR`] and add baked warm local irradiance fill.
#[must_use]
pub fn compute_interior_ambient(
    sample: EgwProbeCell,
    outdoor_color: Color,
    outdoor_brightness: f32,
) -> (Color, f32) {
    let safe_brightness = if outdoor_brightness.is_finite() {
        outdoor_brightness.max(0.0)
    } else {
        0.0
    };
    let sky_vis = if sample.sky_visibility.is_finite() {
        sample.sky_visibility.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let irr = Vec3::new(
        if sample.irradiance[0].is_finite() {
            sample.irradiance[0].max(0.0)
        } else {
            0.0
        },
        if sample.irradiance[1].is_finite() {
            sample.irradiance[1].max(0.0)
        } else {
            0.0
        },
        if sample.irradiance[2].is_finite() {
            sample.irradiance[2].max(0.0)
        } else {
            0.0
        },
    );

    if sky_vis >= 0.9999 && irr.length_squared() <= 1e-8 {
        return (outdoor_color, safe_brightness);
    }

    let sky_factor =
        EGW_INTERIOR_MIN_AMBIENT_FACTOR + (1.0 - EGW_INTERIOR_MIN_AMBIENT_FACTOR) * sky_vis;
    let out_lin = outdoor_color.to_linear();
    let base_rgb = Vec3::new(out_lin.red, out_lin.green, out_lin.blue).max(Vec3::ZERO)
        * safe_brightness
        * sky_factor;
    let fill_rgb = irr * (safe_brightness * EGW_PROBE_IRRADIANCE_FILL_SCALE);
    let total = (base_rgb + fill_rgb).max(Vec3::ZERO);
    let peak = total.max_element();
    if !peak.is_finite() || peak <= 1e-5 {
        return (outdoor_color, 0.0);
    }
    let norm = (total / peak).clamp(Vec3::ZERO, Vec3::ONE);
    (Color::linear_rgb(norm.x, norm.y, norm.z), peak)
}

/// Convert an `EPV1` probe sample into entity lighting `(flat_srgb_tint, ambient_linear,
/// directed_linear, dir_bevy)` compatible with [`ModelMaterialCache`] and `q3_enhanced.wgsl`.
#[must_use]
pub fn sample_probe_entity_lighting(
    sample: EgwProbeCell,
    outdoor_ambient_lin: Vec3,
    outdoor_sun_lin: Vec3,
    sun_dir_et: Vec3,
) -> (Color, Vec3, Vec3, Vec3) {
    let sky_vis = if sample.sky_visibility.is_finite() {
        sample.sky_visibility.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let irr = Vec3::new(
        if sample.irradiance[0].is_finite() {
            sample.irradiance[0].max(0.0)
        } else {
            0.0
        },
        if sample.irradiance[1].is_finite() {
            sample.irradiance[1].max(0.0)
        } else {
            0.0
        },
        if sample.irradiance[2].is_finite() {
            sample.irradiance[2].max(0.0)
        } else {
            0.0
        },
    );

    let sky_factor =
        EGW_INTERIOR_MIN_AMBIENT_FACTOR + (1.0 - EGW_INTERIOR_MIN_AMBIENT_FACTOR) * sky_vis;
    let ambient_lin = (outdoor_ambient_lin.max(Vec3::ZERO) * sky_factor + irr * 0.65)
        .clamp(Vec3::splat(0.04), Vec3::ONE);
    let directed_lin = (outdoor_sun_lin.max(Vec3::ZERO) * sky_vis).clamp(Vec3::ZERO, Vec3::ONE);
    let toward_sun_bevy = et_to_bevy_normal(-sun_dir_et);
    let dir_bevy = if toward_sun_bevy.is_finite() && toward_sun_bevy.length_squared() > 1e-6 {
        toward_sun_bevy.normalize()
    } else {
        Vec3::Y
    };

    let combined_lin = (ambient_lin + directed_lin * 0.45).clamp(Vec3::ZERO, Vec3::ONE);
    let s = Color::linear_rgb(combined_lin.x, combined_lin.y, combined_lin.z).to_srgba();
    let flat_tint = Color::srgb(
        s.red.clamp(EGW_PROBE_ENTITY_MIN_FLOOR, 1.0),
        s.green.clamp(EGW_PROBE_ENTITY_MIN_FLOOR, 1.0),
        s.blue.clamp(EGW_PROBE_ENTITY_MIN_FLOOR, 1.0),
    );
    (flat_tint, ambient_lin, directed_lin, dir_bevy)
}

/// `PostUpdate` (before `TransformSystems::Propagate`): samples the loaded `.egw` `EPV1` probe
/// grid at the main camera position and smoothly modulates [`GlobalAmbientLight`] between outdoor
/// sky ambient and sheltered interior lighting + warm baked irradiance (#154).
#[allow(clippy::type_complexity)]
pub fn update_egw_camera_interior_probe_system(
    probe_state: Res<EgwProbeGridState>,
    settings: Option<Res<RenderSettings>>,
    cameras: Query<
        &Transform,
        (
            With<Camera3d>,
            Without<crate::render::sky::SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut ambient: Option<ResMut<GlobalAmbientLight>>,
    mut last_sample: Local<Option<EgwProbeCell>>,
) {
    let Some(grid) = probe_state.grid.as_ref() else {
        if last_sample.is_some() {
            *last_sample = None;
        }
        return;
    };
    let Some(cam_tf) = cameras.iter().next() else {
        return;
    };
    let cam_et = bevy_to_et_pos(cam_tf.translation);
    let sample = sample_probe_grid_et(grid, cam_et);
    let settings_changed = settings.as_ref().is_some_and(|s| s.is_changed());
    let sample_changed = probe_state.is_changed()
        || settings_changed
        || last_sample.is_none_or(|prev| {
            (prev.sky_visibility - sample.sky_visibility).abs() > 1e-3
                || (prev.irradiance[0] - sample.irradiance[0]).abs() > 1e-3
                || (prev.irradiance[1] - sample.irradiance[1]).abs() > 1e-3
                || (prev.irradiance[2] - sample.irradiance[2]).abs() > 1e-3
        });
    if !sample_changed {
        return;
    }
    *last_sample = Some(sample);

    let outdoor_brightness =
        settings
            .as_deref()
            .map_or(probe_state.outdoor_ambient_brightness, |s| {
                if s.profile().hdr_enabled {
                    crate::render::presets::EGW_IBL_AMBIENT_BRIGHTNESS
                } else {
                    crate::render::presets::EGW_FLAT_AMBIENT_BRIGHTNESS
                }
            });
    let (color, brightness) = compute_interior_ambient(
        sample,
        probe_state.outdoor_ambient_color,
        outdoor_brightness,
    );
    if let Some(amb) = ambient.as_deref_mut()
        && (amb.color != color || (amb.brightness - brightness).abs() > 0.05)
    {
        amb.color = color;
        amb.brightness = brightness;
        amb.affects_lightmapped_meshes = false;
    }
}

/// Mesh material handles and optional per-instance [`MeshTag`] of a probe-lit entity.
type ProbeTargetData = (
    Option<&'static LightgridTemplate>,
    Option<&'static mut MeshMaterial3d<StandardMaterial>>,
    Option<&'static mut MeshMaterial3d<Q3EnhancedMaterial>>,
    Option<&'static mut MeshTag>,
);

/// All dynamic (`LightgridLit`) and sheltered static (`EgwProbeLit`) probe-lit roots.
type ProbeAllRootsQuery<'w, 's> =
    Query<'w, 's, (Entity, &'static GlobalTransform), Or<(With<LightgridLit>, With<EgwProbeLit>)>>;

/// Moved or newly spawned probe-lit roots (skips stationary static props on steady frames).
type ProbeChangedRootsQuery<'w, 's> = Query<
    'w,
    's,
    (Entity, &'static GlobalTransform),
    (
        Or<(With<LightgridLit>, With<EgwProbeLit>)>,
        Or<(
            Changed<GlobalTransform>,
            Added<LightgridLit>,
            Added<EgwProbeLit>,
        )>,
    ),
>;

/// Asset bundle for [`update_egw_dynamic_probes_system`] (keeps parameter count compact).
#[derive(bevy::ecs::system::SystemParam)]
pub struct ProbeMaterialAssets<'w> {
    cache: ResMut<'w, ModelMaterialCache>,
    animations: ResMut<'w, Q3MaterialAnimations>,
    std_materials: ResMut<'w, Assets<StandardMaterial>>,
    q3_materials: ResMut<'w, Assets<Q3EnhancedMaterial>>,
    images: Option<ResMut<'w, Assets<Image>>>,
}

impl ProbeMaterialAssets<'_> {
    #[allow(clippy::too_many_arguments)]
    fn apply(
        &mut self,
        commands: &mut Commands,
        entity: Entity,
        template: &ModelMaterial,
        flat_key: LightgridVariantKey,
        q3_key: LightgridVariantKey,
        instanced_slot: Option<u16>,
        std_mat: Option<Mut<MeshMaterial3d<StandardMaterial>>>,
        q3_mat: Option<Mut<MeshMaterial3d<Q3EnhancedMaterial>>>,
        mesh_tag: Option<Mut<MeshTag>>,
    ) {
        match (template, std_mat, q3_mat) {
            (ModelMaterial::Standard(h), Some(mut mat), _) => {
                let handle = self
                    .cache
                    .standard_variant(h, flat_key, &mut self.std_materials);
                if mat.0 != handle {
                    mat.0 = handle;
                }
            }
            (ModelMaterial::Enhanced(h), _, Some(mut mat)) => {
                if let Some(slot) = instanced_slot
                    && let Some(instanced) = self.cache.q3_instanced_variant(
                        h,
                        &mut self.q3_materials,
                        &mut self.animations,
                    )
                {
                    if mat.0 != instanced {
                        mat.0 = instanced;
                    }
                    let desired = MeshTag::new(u32::from(slot));
                    if let Some(mut tag) = mesh_tag {
                        tag.set_if_neq(desired);
                    } else {
                        commands.entity(entity).insert(desired);
                    }
                    return;
                }
                let handle =
                    self.cache
                        .q3_variant(h, q3_key, &mut self.q3_materials, &mut self.animations);
                if mat.0 != handle {
                    mat.0 = handle;
                }
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_probe_to_root(
    commands: &mut Commands,
    root: Entity,
    global_tf: &GlobalTransform,
    grid: &EgwProbeGrid,
    outdoor_ambient_lin: Vec3,
    outdoor_sun_lin: Vec3,
    sun_dir_et: Vec3,
    force_refresh: bool,
    applied_cache: &mut HashMap<Entity, ([u8; 3], u8)>,
    assets: &mut ProbeMaterialAssets<'_>,
    children: &Query<&Children>,
    targets: &mut Query<ProbeTargetData>,
) {
    let et_pos =
        bevy_to_et_pos(global_tf.translation()) + Vec3::new(0.0, 0.0, ENTITY_PROBE_Z_OFFSET);
    let sample = sample_probe_grid_et(grid, et_pos);
    let (flat_tint, ambient_lin, directed_lin, dir_bevy) =
        sample_probe_entity_lighting(sample, outdoor_ambient_lin, outdoor_sun_lin, sun_dir_et);
    let flat_q = quantize_lightgrid_color(flat_tint);
    let sky_q = (sample.sky_visibility.clamp(0.0, 1.0) * 31.0).round() as u8;
    let bucket = (flat_q, sky_q);
    if !force_refresh && applied_cache.get(&root).copied() == Some(bucket) {
        return;
    }
    applied_cache.insert(root, bucket);

    let flat_key = LightgridVariantKey::Flat(flat_q);
    let q3_key = LightgridVariantKey::directional(ambient_lin, directed_lin, dir_bevy);
    let instanced_slot = assets.cache.upsert_lightgrid_slot(
        root,
        ambient_lin,
        directed_lin,
        dir_bevy,
        Vec3::ZERO,
        0.0,
    );

    if let Ok((Some(template), std_mat, q3_mat, mesh_tag)) = targets.get_mut(root) {
        let template = template.0.clone();
        assets.apply(
            commands,
            root,
            &template,
            flat_key,
            q3_key,
            instanced_slot,
            std_mat,
            q3_mat,
            mesh_tag,
        );
    }
    for child in children.iter_descendants(root) {
        if let Ok((Some(template), std_mat, q3_mat, mesh_tag)) = targets.get_mut(child) {
            let template = template.0.clone();
            assets.apply(
                commands,
                child,
                &template,
                flat_key,
                q3_key,
                instanced_slot,
                std_mat,
                q3_mat,
                mesh_tag,
            );
        }
    }
}

/// `PostUpdate` (after [`crate::render::update_dynamic_lightgrid_system`], before
/// `apply_model_fade_system`): applies `EPV1` volumetric interior probe lighting to dynamic
/// [`LightgridLit`] entities and sheltered [`EgwProbeLit`] static props on `.egw` maps (#154).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_egw_dynamic_probes_system(
    mut commands: Commands,
    probe_state: Res<EgwProbeGridState>,
    mut assets: ProbeMaterialAssets,
    mut root_sets: ParamSet<(ProbeAllRootsQuery, ProbeChangedRootsQuery)>,
    added_templates: Query<Entity, Added<LightgridTemplate>>,
    children: Query<&Children>,
    parents: Query<&ChildOf>,
    mut targets: Query<ProbeTargetData>,
    mut applied_cache: Local<HashMap<Entity, ([u8; 3], u8)>>,
    mut frames: Local<u32>,
) {
    let Some(grid) = probe_state.grid.as_ref() else {
        if !applied_cache.is_empty() {
            applied_cache.clear();
        }
        return;
    };

    *frames = frames.wrapping_add(1);
    if frames.is_multiple_of(PROBE_CACHE_RECLAIM_FRAMES) && !applied_cache.is_empty() {
        let all_roots = root_sets.p0();
        applied_cache.retain(|&e, _| all_roots.get(e).is_ok());
    }

    let amb_lin = probe_state.outdoor_ambient_color.to_linear();
    let outdoor_ambient_lin = Vec3::new(amb_lin.red, amb_lin.green, amb_lin.blue).max(Vec3::ZERO);
    let outdoor_sun_lin = probe_state.outdoor_sun_color;
    let sun_dir_et = probe_state.outdoor_sun_direction_et;
    let refresh_all = probe_state.is_changed();
    if refresh_all {
        applied_cache.clear();
    }

    if refresh_all {
        for (root, global_tf) in &root_sets.p0() {
            apply_probe_to_root(
                &mut commands,
                root,
                global_tf,
                grid,
                outdoor_ambient_lin,
                outdoor_sun_lin,
                sun_dir_et,
                true,
                &mut applied_cache,
                &mut assets,
                &children,
                &mut targets,
            );
        }
    } else {
        for (root, global_tf) in &root_sets.p1() {
            apply_probe_to_root(
                &mut commands,
                root,
                global_tf,
                grid,
                outdoor_ambient_lin,
                outdoor_sun_lin,
                sun_dir_et,
                false,
                &mut applied_cache,
                &mut assets,
                &children,
                &mut targets,
            );
        }
    }

    if !added_templates.is_empty() {
        let all_roots = root_sets.p0();
        for entity in &added_templates {
            let found = std::iter::once(entity)
                .chain(parents.iter_ancestors(entity))
                .find_map(|e| all_roots.get(e).ok());
            let Some((root, global_tf)) = found else {
                continue;
            };
            let et_pos = bevy_to_et_pos(global_tf.translation())
                + Vec3::new(0.0, 0.0, ENTITY_PROBE_Z_OFFSET);
            let sample = sample_probe_grid_et(grid, et_pos);
            let (flat_tint, ambient_lin, directed_lin, dir_bevy) = sample_probe_entity_lighting(
                sample,
                outdoor_ambient_lin,
                outdoor_sun_lin,
                sun_dir_et,
            );
            let flat_key = LightgridVariantKey::Flat(quantize_lightgrid_color(flat_tint));
            let q3_key = LightgridVariantKey::directional(ambient_lin, directed_lin, dir_bevy);
            let instanced_slot = assets.cache.lightgrid_slot_for(root).or_else(|| {
                assets.cache.upsert_lightgrid_slot(
                    root,
                    ambient_lin,
                    directed_lin,
                    dir_bevy,
                    Vec3::ZERO,
                    0.0,
                )
            });
            if let Ok((Some(template), std_mat, q3_mat, mesh_tag)) = targets.get_mut(entity) {
                let template = template.0.clone();
                assets.apply(
                    &mut commands,
                    entity,
                    &template,
                    flat_key,
                    q3_key,
                    instanced_slot,
                    std_mat,
                    q3_mat,
                    mesh_tag,
                );
            }
        }
    }

    assets
        .cache
        .flush_lightgrid_table_image(assets.images.as_deref_mut());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::coords::et_to_bevy_pos;

    fn bunker_probe_grid() -> EgwProbeGrid {
        // 2x1x1 grid covering x in [0, 256], y in [0, 128], z in [0, 128]:
        // cell (0,0,0) = enclosed bunker interior (sky=0.0, warm lamp irradiance),
        // cell (1,0,0) = open outdoor sky (sky=1.0, zero local irradiance).
        EgwProbeGrid {
            mins: [0.0, 0.0, 0.0],
            maxs: [256.0, 128.0, 128.0],
            cell_size: [128.0, 128.0, 128.0],
            dims: [2, 1, 1],
            cells: vec![
                EgwProbeCell {
                    sky_visibility: 0.0,
                    irradiance: [0.35, 0.18, 0.06],
                },
                EgwProbeCell {
                    sky_visibility: 1.0,
                    irradiance: [0.0, 0.0, 0.0],
                },
            ],
        }
    }

    #[test]
    fn probe_sampling_distinguishes_interior_from_outdoor_and_fades_outside_bounds() {
        let grid = bunker_probe_grid();

        let inside = sample_probe_grid_et(&grid, Vec3::new(32.0, 64.0, 64.0));
        assert!(inside.sky_visibility < 0.05);
        assert!(inside.irradiance[0] > 0.30);
        assert!(is_position_sheltered_or_lit(
            &grid,
            Vec3::new(32.0, 64.0, 64.0)
        ));

        let outside_cell = sample_probe_grid_et(&grid, Vec3::new(224.0, 64.0, 64.0));
        assert!(outside_cell.sky_visibility > 0.95);
        assert!(outside_cell.irradiance[0] < 0.02);
        assert!(!is_position_sheltered_or_lit(
            &grid,
            Vec3::new(224.0, 64.0, 64.0)
        ));

        // Far outside localized bunker probe volume returns cleanly to open outdoor sky.
        let far_out = sample_probe_grid_et(&grid, Vec3::new(-4096.0, 0.0, 64.0));
        assert_eq!(far_out, EgwProbeCell::default());
    }

    #[test]
    fn interior_ambient_darkens_unlit_bunkers_and_adds_warm_irradiance() {
        let outdoor_color = Color::linear_rgb(0.22, 0.28, 0.38);
        let outdoor_lux = 940.0;

        let open = compute_interior_ambient(EgwProbeCell::default(), outdoor_color, outdoor_lux);
        assert_eq!(open, (outdoor_color, outdoor_lux));

        let unlit_bunker = compute_interior_ambient(
            EgwProbeCell {
                sky_visibility: 0.0,
                irradiance: [0.0, 0.0, 0.0],
            },
            outdoor_color,
            outdoor_lux,
        );
        let out_energy = outdoor_color.to_linear().red * outdoor_lux;
        let dark_energy = unlit_bunker.0.to_linear().red * unlit_bunker.1;
        assert!(dark_energy < out_energy * 0.20);

        let warm_bunker = compute_interior_ambient(
            EgwProbeCell {
                sky_visibility: 0.0,
                irradiance: [0.45, 0.22, 0.06],
            },
            outdoor_color,
            outdoor_lux,
        );
        let warm_lin = warm_bunker.0.to_linear();
        assert!(
            warm_lin.red > warm_lin.blue,
            "warm interior irradiance should shift ambient warmer than outdoor sky"
        );
        assert!(warm_bunker.1 > unlit_bunker.1);
    }

    #[test]
    fn camera_and_dynamic_probe_systems_shade_indoor_and_outdoor_entities() {
        let mut probe_state = EgwProbeGridState::default();
        probe_state.set(bunker_probe_grid(), &EgwSunLight::default(), 940.0);

        let mut app = App::new();
        app.init_resource::<GlobalAmbientLight>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Q3EnhancedMaterial>>()
            .init_resource::<Assets<Image>>()
            .init_resource::<ModelMaterialCache>()
            .init_resource::<Q3MaterialAnimations>()
            .insert_resource(probe_state)
            .add_systems(
                Update,
                (
                    update_egw_camera_interior_probe_system,
                    update_egw_dynamic_probes_system,
                ),
            );

        let cam = app
            .world_mut()
            .spawn((
                Camera3d::default(),
                Transform::from_translation(et_to_bevy_pos(Vec3::new(32.0, 64.0, 64.0))),
            ))
            .id();

        let template = app
            .world_mut()
            .resource_mut::<Assets<Q3EnhancedMaterial>>()
            .add(Q3EnhancedMaterial::default());
        let model = ModelMaterial::Enhanced(template.clone());

        let indoor_root = app
            .world_mut()
            .spawn((
                GlobalTransform::from_translation(et_to_bevy_pos(Vec3::new(32.0, 64.0, 32.0))),
                LightgridLit::default(),
            ))
            .id();
        let indoor_child = app
            .world_mut()
            .spawn((
                MeshMaterial3d(template.clone()),
                LightgridTemplate(model.clone()),
                ChildOf(indoor_root),
            ))
            .id();

        let outdoor_root = app
            .world_mut()
            .spawn((
                GlobalTransform::from_translation(et_to_bevy_pos(Vec3::new(224.0, 64.0, 32.0))),
                EgwProbeLit,
            ))
            .id();
        let outdoor_child = app
            .world_mut()
            .spawn((
                MeshMaterial3d(template),
                LightgridTemplate(model),
                ChildOf(outdoor_root),
            ))
            .id();

        app.update();

        // Camera inside bunker: ambient shifted warmer (red > blue) than outdoor sky ambient.
        let amb_in = app.world().resource::<GlobalAmbientLight>().clone();
        let amb_in_lin = amb_in.color.to_linear();
        assert!(amb_in_lin.red > amb_in_lin.blue);

        // Both indoor dynamic entity and outdoor probe-lit prop received distinct instanced slots.
        let tag_in = app
            .world()
            .get::<MeshTag>(indoor_child)
            .expect("indoor MeshTag")
            .value;
        let tag_out = app
            .world()
            .get::<MeshTag>(outdoor_child)
            .expect("outdoor MeshTag")
            .value;
        assert!(tag_in > 0 && tag_out > 0 && tag_in != tag_out);

        let img = app
            .world()
            .resource::<Assets<Image>>()
            .get(&ModelMaterialCache::LIGHTGRID_TABLE_TEXTURE_HANDLE)
            .expect("lightgrid table image");
        let raw = img.data.as_ref().expect("table bytes");
        assert_ne!(
            &raw[(tag_in as usize) * 32..(tag_in as usize) * 32 + 32],
            &raw[(tag_out as usize) * 32..(tag_out as usize) * 32 + 32],
        );

        // Stepping camera outdoors restores outdoor blue-sky ambient.
        app.world_mut()
            .get_mut::<Transform>(cam)
            .unwrap()
            .translation = et_to_bevy_pos(Vec3::new(224.0, 64.0, 64.0));
        app.update();
        let amb_out = app.world().resource::<GlobalAmbientLight>().clone();
        assert_eq!(amb_out.brightness, 940.0);
    }
}

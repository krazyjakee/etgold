//! Translucent water surface rendering and camera submersion fog for ETGold World (`.egw`)
//! maps (#152).
//!
//! Splits water surfaces (both turnkey `[[world.water]]` planes and TrenchBroom `.egwsurf`
//! brushes with `surfaceparm water` / `trans` / `liquids` shaders) out of opaque brush batches
//! into a dedicated translucent [`Q3EnhancedMaterial`] water pass (`Q3_FLAG_IS_WATER`,
//! [`AlphaMode::Blend`], animated ripples, shoreline depth fade, reflections, and
//! [`NotShadowCaster`]), and samples camera submersion against `CONTENTS_WATER` volumes to drive
//! [`GlobalFogState`] and [`Q3_GLOBAL_SCENE_TEXTURE_HANDLE`].

use std::collections::HashMap;

use bevy::asset::RenderAssetUsages;
use bevy::light::NotShadowCaster;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use etgold_bsp::{EgwBrushFace, EgwCollisionBrush, EgwManifest, EgwSurfaceTable};
use etgold_physics::CONTENTS_WATER;
use etgold_shader::{
    BlendFunc, CullMode, ShaderDef, ShaderLibrary, SurfaceParms, TcMod, derive_pbr_hint,
};

use super::EgwWorldEntity;
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_normal, et_to_bevy_pos};
use crate::render::fog::{FogMode, FogSpec, GlobalFogState, SubmersionMedium};
use crate::render::lighting::MapEntity;
use crate::render::material::{
    Q3_FLAG_GLOBAL_FOG, Q3_FLAG_HAS_TC_TURB, Q3_FLAG_IS_WATER, Q3_GLOBAL_SCENE_TEXTURE_HANDLE,
    Q3_MAX_STAGE_LAYERS, Q3EnhancedMaterial, Q3MaterialBuildInputs, build_q3_enhanced_material,
};
use crate::render::models::ensure_valid_mesh_tangents;
use crate::render::presets::RenderSettings;

/// Default shader fallback for `CONTENTS_WATER` brushes without an explicit `.egwsurf` face.
pub const DEFAULT_EGW_WATER_SHADER: &str = "textures/liquids_sd/siwa_water";

/// Default underwater fog sRGB tint used when the `.egw` worldspawn omits `waterfogvars`.
pub const DEFAULT_EGW_WATER_FOG_COLOR: glam::Vec3 = glam::Vec3::new(0.06, 0.22, 0.28);

/// Default underwater exponential fog density (`GL_EXP`, per Quake unit).
pub const DEFAULT_EGW_WATER_FOG_DENSITY: f32 = 0.0022;

/// Maximum subdivision quads emitted for a single procedural `.egw` water mesh.
const MAX_EGW_WATER_QUADS: usize = 4096;

/// Reference texel span (Quake units) matching id Tech 3 world UV scaling.
const REFERENCE_TEX_SPAN: f32 = 128.0;

/// Marker component attached to spawned `.egw` translucent water surface entities.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct EgwWaterSurface;

/// Runtime representation of one `.egw` water volume in native id Tech 3 Z-up space.
#[derive(Debug, Clone, PartialEq)]
pub struct EgwWaterVolume {
    /// Z-up minimum bound `[min_x, min_y, bottom_z]`.
    pub mins: glam::Vec3,
    /// Z-up maximum bound `[max_x, max_y, water_z]`.
    pub maxs: glam::Vec3,
    /// Water surface plane Z elevation (Z-up Quake units).
    pub water_z: f32,
    /// Bottom Z elevation of the water volume (Z-up Quake units).
    pub bottom_z: f32,
    /// Q3 water shader path associated with this volume.
    pub shader: String,
    /// Underwater fog sRGB tint (`0..=1`).
    pub fog_color: glam::Vec3,
    /// Underwater exponential fog density (per Quake unit).
    pub fog_density: f32,
}

impl EgwWaterVolume {
    /// Builds an [`EgwWaterVolume`] from a `CONTENTS_WATER` [`EgwCollisionBrush`], returning
    /// `None` for non-water or degenerate brushes.
    #[must_use]
    pub fn from_collision_brush(
        brush: &EgwCollisionBrush,
        shader: impl Into<String>,
        fog_color: glam::Vec3,
        fog_density: f32,
    ) -> Option<Self> {
        if (brush.contents & CONTENTS_WATER) == 0 {
            return None;
        }
        let mins = glam::Vec3::from_array(brush.mins);
        let maxs = glam::Vec3::from_array(brush.maxs);
        if !mins.is_finite() || !maxs.is_finite() || !mins.cmplt(maxs).all() {
            return None;
        }
        Some(Self {
            mins,
            maxs,
            water_z: maxs.z,
            bottom_z: mins.z,
            shader: shader.into(),
            fog_color,
            fog_density: if fog_density.is_finite() {
                fog_density.max(0.0)
            } else {
                DEFAULT_EGW_WATER_FOG_DENSITY
            },
        })
    }

    /// Returns `true` when `point_et` (Z-up Quake units) is submerged inside this water volume
    /// (strictly below `water_z` and within the volume's XY and `bottom_z` bounds).
    #[inline]
    #[must_use]
    pub fn contains_camera(&self, point_et: glam::Vec3) -> bool {
        point_et.is_finite()
            && point_et.x >= self.mins.x
            && point_et.x <= self.maxs.x
            && point_et.y >= self.mins.y
            && point_et.y <= self.maxs.y
            && point_et.z >= self.bottom_z
            && point_et.z < self.water_z
    }
}

/// Active `.egw` water volumes tracked for runtime underwater camera fog / tint updates.
#[derive(Resource, Debug, Clone, Default)]
pub struct EgwWaterState {
    /// Water volumes extracted from the loaded `.egw` manifest and `.egwsurf` companion.
    pub volumes: Vec<EgwWaterVolume>,
    /// Last sampled underwater state so [`GlobalFogState`] only mutates on transitions.
    pub last_sample: Option<EgwUnderwaterSample>,
}

/// Camera submersion result returned by [`sample_egw_underwater_state`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EgwUnderwaterSample {
    /// Active liquid medium (`SubmersionMedium::Water`).
    pub medium: SubmersionMedium,
    /// Native id Tech 3 Z-up water surface elevation.
    pub water_surface_z_et: f32,
    /// Converted Bevy Y-up water surface height for [`GlobalFogState::water_surface_y`] and
    /// [`Q3_GLOBAL_SCENE_TEXTURE_HANDLE`].
    pub water_surface_y: f32,
    /// Positive vertical depth of the camera below the water plane (Quake units).
    pub depth_below_surface: f32,
    /// Underwater fog sRGB tint (`0..=1`).
    pub fog_color: glam::Vec3,
    /// Underwater exponential fog density (`GL_EXP`, per Quake unit).
    pub fog_density: f32,
}

impl EgwUnderwaterSample {
    /// Converts this underwater sample into a [`FogSpec`] for [`GlobalFogState::water`].
    #[must_use]
    pub fn to_fog_spec(&self) -> FogSpec {
        let color = glam::Vec3::new(
            self.fog_color.x.clamp(0.0, 1.0),
            self.fog_color.y.clamp(0.0, 1.0),
            self.fog_color.z.clamp(0.0, 1.0),
        );
        let density = if self.fog_density.is_finite() && self.fog_density > 0.0 {
            self.fog_density
        } else {
            DEFAULT_EGW_WATER_FOG_DENSITY
        };
        FogSpec {
            color,
            mode: FogMode::Exponential { density },
        }
    }
}

/// Classifies whether an `.egwsurf` or `[[world.water]]` face belongs on the dedicated
/// translucent water render pass rather than the opaque world brush batch (#152).
#[must_use]
pub fn is_egw_water_shader(shader_name: &str, shader_def: Option<&ShaderDef>) -> bool {
    if let Some(def) = shader_def
        && (def.pbr_hint.is_water
            || def
                .surface_parms
                .intersects(SurfaceParms::WATER | SurfaceParms::SLIME | SurfaceParms::LAVA))
    {
        return true;
    }
    let lower = shader_name.trim().replace('\\', "/").to_ascii_lowercase();
    if lower.starts_with("textures/liquids/")
        || lower.starts_with("textures/liquids_sd/")
        || lower.starts_with("liquids/")
        || lower.starts_with("liquids_sd/")
        || lower == "common/water"
        || lower == "textures/common/water"
    {
        return true;
    }
    shader_def.is_some_and(|def| {
        def.surface_parms.contains(SurfaceParms::TRANSLUCENT) && lower.contains("water")
    })
}

/// Splits `.egwsurf` brush faces into `(opaque_faces, water_faces)` using [`is_egw_water_shader`]
/// so water surfaces render on the dedicated translucent water pass (#152).
#[must_use]
pub fn partition_egw_brush_faces<'a>(
    faces: &'a [EgwBrushFace],
    shaders: &ShaderLibrary,
) -> (Vec<&'a EgwBrushFace>, Vec<&'a EgwBrushFace>) {
    let mut opaque = Vec::with_capacity(faces.len());
    let mut water = Vec::new();
    for face in faces {
        let def = shaders.get(&face.shader);
        if is_egw_water_shader(&face.shader, def) {
            water.push(face);
        } else {
            opaque.push(face);
        }
    }
    (opaque, water)
}

/// Extracts all [`EgwWaterVolume`] entries from `manifest` (covering both `[[world.water]]` and
/// TrenchBroom `CONTENTS_WATER` brushes) together with optional worldspawn `waterfogvars`.
#[must_use]
pub fn collect_egw_water_volumes(
    manifest: &EgwManifest,
    surface_table: Option<&EgwSurfaceTable>,
) -> Vec<EgwWaterVolume> {
    let (fog_color, fog_density) = parse_worldspawn_waterfogvars(&manifest.entity_string)
        .unwrap_or((DEFAULT_EGW_WATER_FOG_COLOR, DEFAULT_EGW_WATER_FOG_DENSITY));

    let mut brush_shaders: HashMap<u32, &str> = HashMap::new();
    if let Some(table) = surface_table {
        for face in &table.faces {
            brush_shaders
                .entry(face.brush)
                .or_insert(face.shader.as_str());
        }
    }

    let mut volumes = Vec::new();
    for (idx, brush) in manifest.collision_brushes.iter().enumerate() {
        let shader = u32::try_from(idx)
            .ok()
            .and_then(|i| brush_shaders.get(&i).copied())
            .unwrap_or(DEFAULT_EGW_WATER_SHADER);
        if let Some(vol) =
            EgwWaterVolume::from_collision_brush(brush, shader, fog_color, fog_density)
        {
            volumes.push(vol);
        }
    }
    volumes
}

/// Parses a W:ET worldspawn `"waterfogvars"` key (`"<density> <r> <g> <b>"`) from `entity_string`.
fn parse_worldspawn_waterfogvars(entity_string: &str) -> Option<(glam::Vec3, f32)> {
    let key_idx = entity_string.find("\"waterfogvars\"")?;
    let after_key = &entity_string[key_idx + "\"waterfogvars\"".len()..];
    let first_quote = after_key.find('"')?;
    let rest = &after_key[first_quote + 1..];
    let end_quote = rest.find('"')?;
    let val = &rest[..end_quote];
    let mut parts = val.split_whitespace();
    let density: f32 = parts.next()?.parse().ok()?;
    let r: f32 = parts.next()?.parse().ok()?;
    let g: f32 = parts.next()?.parse().ok()?;
    let b: f32 = parts.next()?.parse().ok()?;
    if !density.is_finite() || density < 0.0 || !r.is_finite() || !g.is_finite() || !b.is_finite() {
        return None;
    }
    Some((
        glam::Vec3::new(r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)),
        density,
    ))
}

/// Builds a translucent ETGold water [`Q3EnhancedMaterial`] (`Q3_FLAG_IS_WATER`,
/// [`AlphaMode::Blend`], animated ripples, shoreline depth fade, reflections, and
/// [`Q3_GLOBAL_SCENE_TEXTURE_HANDLE`]) for `.egw` water surfaces (#152).
#[must_use]
pub fn build_egw_water_material(
    shader_name: &str,
    shader_def: Option<&ShaderDef>,
    diffuse_texture: Handle<Image>,
    normal_texture: Option<Handle<Image>>,
    settings: &RenderSettings,
    tint_color: Option<glam::Vec3>,
) -> Q3EnhancedMaterial {
    let mut def = match shader_def {
        Some(existing) => existing.clone(),
        None => {
            let mut synth = ShaderLibrary::default_for_texture(shader_name);
            if let Some(stage) = synth.stages.first_mut() {
                stage.blend_func = Some(BlendFunc::BLEND);
                stage.depth_write = false;
                stage.tc_mods.push(TcMod::Scroll { s: 0.025, t: 0.015 });
                stage.tc_mods.push(TcMod::Turb {
                    base: 0.0,
                    amplitude: 0.04,
                    phase: 0.0,
                    freq: 0.25,
                });
            }
            synth
        }
    };
    def.surface_parms |= SurfaceParms::WATER | SurfaceParms::TRANSLUCENT;
    def.cull = CullMode::None;
    def.pbr_hint = derive_pbr_hint(&def);
    def.pbr_hint.is_water = true;

    let mut material = build_q3_enhanced_material(Q3MaterialBuildInputs {
        shader: &def,
        diffuse_texture,
        normal_texture,
        roughness_texture: None,
        height_texture: None,
        diffuse_dims: None,
        has_lightmap: false,
        settings,
        layer_textures: [const { None }; Q3_MAX_STAGE_LAYERS],
    });

    material.base.alpha_mode = AlphaMode::Blend;
    material.base.double_sided = true;
    material.base.cull_mode = None;
    if let Some(tint) = tint_color
        && tint.is_finite()
    {
        material.base.base_color = Color::srgba(
            tint.x.clamp(0.0, 1.0),
            tint.y.clamp(0.0, 1.0),
            tint.z.clamp(0.0, 1.0),
            0.78,
        );
    } else if material.base.base_color.alpha() >= 0.99 {
        material.base.base_color = material.base.base_color.with_alpha(0.78);
    }
    material.extension.params.flags |= Q3_FLAG_IS_WATER | Q3_FLAG_GLOBAL_FOG;
    if shader_def.is_none() {
        material.extension.params.flags |= Q3_FLAG_HAS_TC_TURB;
    }
    material.extension.global_scene_texture = Some(Q3_GLOBAL_SCENE_TEXTURE_HANDLE);
    material
}

/// Builds a subdivided Bevy Y-up translucent water surface [`Mesh`] from Z-up world coordinates
/// (`mins_xy..maxs_xy` at `water_z`), ready to spawn with [`NotShadowCaster`] (#152).
#[must_use]
pub fn build_egw_water_mesh(
    mins_xy: [f32; 2],
    maxs_xy: [f32; 2],
    water_z: f32,
    tile_size: f32,
    uv_scale: f32,
) -> Mesh {
    let span_x = (maxs_xy[0] - mins_xy[0]).max(1.0);
    let span_y = (maxs_xy[1] - mins_xy[1]).max(1.0);
    let safe_tile = if tile_size.is_finite() && tile_size > 0.0 {
        tile_size
    } else {
        512.0
    };
    let mut nx = (span_x / safe_tile).ceil().max(1.0) as usize;
    let mut ny = (span_y / safe_tile).ceil().max(1.0) as usize;
    while nx.saturating_mul(ny) > MAX_EGW_WATER_QUADS {
        if nx >= ny && nx > 1 {
            nx = nx.div_ceil(2);
        } else if ny > 1 {
            ny = ny.div_ceil(2);
        } else {
            break;
        }
    }

    let vx = nx + 1;
    let vy = ny + 1;
    let vertex_count = vx * vy;
    let step_x = span_x / (nx as f32);
    let step_y = span_y / (ny as f32);
    let uv_unit = if uv_scale.is_finite() && uv_scale > 0.0 {
        uv_scale
    } else {
        1.0
    } / REFERENCE_TEX_SPAN;
    let up_bevy = et_to_bevy_normal(glam::Vec3::Z).to_array();

    let mut positions = Vec::with_capacity(vertex_count);
    let mut normals = Vec::with_capacity(vertex_count);
    let mut uvs = Vec::with_capacity(vertex_count);
    for iy in 0..vy {
        let y = if iy == ny {
            maxs_xy[1]
        } else {
            mins_xy[1] + (iy as f32) * step_y
        };
        for ix in 0..vx {
            let x = if ix == nx {
                maxs_xy[0]
            } else {
                mins_xy[0] + (ix as f32) * step_x
            };
            positions.push(et_to_bevy_pos(glam::Vec3::new(x, y, water_z)).to_array());
            normals.push(up_bevy);
            uvs.push([x * uv_unit, -y * uv_unit]);
        }
    }

    let mut indices = Vec::with_capacity(nx * ny * 6);
    for iy in 0..ny {
        for ix in 0..nx {
            let i00 = (iy * vx + ix) as u32;
            let i10 = i00 + 1;
            let i01 = ((iy + 1) * vx + ix) as u32;
            let i11 = i01 + 1;
            // Preserves right-handed +Y upward CCW winding after `(x, y, z) -> (x, z, -y)`.
            indices.extend_from_slice(&[i00, i10, i11, i00, i11, i01]);
        }
    }

    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, vec![[1.0_f32; 4]; vertex_count]);
    if let Ok(max_idx) = u16::try_from(vertex_count.saturating_sub(1))
        && max_idx < u16::MAX
    {
        let u16_indices: Vec<u16> = indices.into_iter().map(|i| i as u16).collect();
        mesh.insert_indices(Indices::U16(u16_indices));
    } else {
        mesh.insert_indices(Indices::U32(indices));
    }
    ensure_valid_mesh_tangents(&mut mesh);
    mesh
}

/// Spawns a translucent `.egw` water surface entity on the transparent pass with
/// [`NotShadowCaster`].
pub fn spawn_egw_water_surface(
    commands: &mut Commands,
    mesh: Handle<Mesh>,
    material: Handle<Q3EnhancedMaterial>,
    label: impl Into<String>,
) -> Entity {
    commands
        .spawn((
            Mesh3d(mesh),
            MeshMaterial3d(material),
            Transform::IDENTITY,
            Visibility::default(),
            NotShadowCaster,
            MapEntity,
            EgwWorldEntity,
            EgwWaterSurface,
            Name::new(label.into()),
        ))
        .id()
}

/// Samples whether `camera_pos_et` (native id Tech 3 Z-up) is submerged below any `.egw` water
/// volume plane, returning underwater fog tint/density and Bevy Y-up `water_surface_y` (#152).
#[must_use]
pub fn sample_egw_underwater_state(
    camera_pos_et: glam::Vec3,
    volumes: &[EgwWaterVolume],
) -> Option<EgwUnderwaterSample> {
    let mut best: Option<&EgwWaterVolume> = None;
    for vol in volumes {
        if vol.contains_camera(camera_pos_et) && best.is_none_or(|prev| vol.water_z > prev.water_z)
        {
            best = Some(vol);
        }
    }
    let vol = best?;
    let surface_bevy = et_to_bevy_pos(glam::Vec3::new(
        camera_pos_et.x,
        camera_pos_et.y,
        vol.water_z,
    ));
    Some(EgwUnderwaterSample {
        medium: SubmersionMedium::Water,
        water_surface_z_et: vol.water_z,
        water_surface_y: surface_bevy.y,
        depth_below_surface: (vol.water_z - camera_pos_et.z).max(0.0),
        fog_color: vol.fog_color,
        fog_density: vol.fog_density,
    })
}

/// Applies an [`EgwUnderwaterSample`] to [`GlobalFogState`], driving both underwater distance fog
/// and [`Q3_GLOBAL_SCENE_TEXTURE_HANDLE`] (`water_surface_y` / `underwater_medium`).
pub fn apply_egw_underwater_to_fog(
    fog: &mut GlobalFogState,
    sample: Option<EgwUnderwaterSample>,
    has_water_volumes: bool,
) {
    if has_water_volumes && !fog.has_liquid {
        fog.has_liquid = true;
    }
    match sample {
        Some(s) => {
            fog.underwater = true;
            fog.submersion_medium = s.medium;
            fog.water_surface_y = Some(s.water_surface_y);
            fog.water = Some(s.to_fog_spec());
        }
        None => {
            if fog.underwater {
                fog.underwater = false;
                fog.submersion_medium = SubmersionMedium::None;
                fog.water_surface_y = None;
            }
        }
    }
}

/// Clears `.egw` water volumes on map unload / classic BSP switch and exits underwater fog if
/// active (#152).
pub fn reset_egw_water_state(water: &mut EgwWaterState, fog: Option<&mut GlobalFogState>) {
    let had_water = !water.volumes.is_empty() || water.last_sample.is_some();
    water.volumes.clear();
    water.last_sample = None;
    if had_water && let Some(fog) = fog {
        apply_egw_underwater_to_fog(fog, None, false);
    }
}

/// `PostUpdate` (after `fog::update_underwater_system`, before `fog::sync_global_fog_system` and
/// `TransformSystems::Propagate`): tracks camera submersion inside loaded `.egw` water volumes
/// and syncs [`GlobalFogState`] for underwater tint and Snell's window surface height (#152).
#[allow(clippy::type_complexity)]
pub fn update_egw_underwater_fog_system(
    mut water: ResMut<EgwWaterState>,
    mut fog: ResMut<GlobalFogState>,
    cameras: Query<
        &Transform,
        (
            With<Camera3d>,
            Without<crate::render::sky::SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
) {
    if water.volumes.is_empty() {
        return;
    }
    let Some(cam_tf) = cameras.iter().next() else {
        return;
    };
    let cam_et = bevy_to_et_pos(cam_tf.translation);
    let sample = sample_egw_underwater_state(cam_et, &water.volumes);
    // `fog::update_underwater_system` runs earlier against the stand-in BSP `ClipMap` (which has
    // no `.egw` water brushes) and resets `fog.underwater` to `false` each frame; re-apply while
    // submerged without mutating `GlobalFogState` on steady dry frames.
    let needs_apply = sample != water.last_sample
        || !fog.has_liquid
        || sample.is_some_and(|s| {
            !fog.underwater
                || fog.submersion_medium != s.medium
                || fog
                    .water_surface_y
                    .is_none_or(|y| (y - s.water_surface_y).abs() > 1.0)
        });
    if needs_apply {
        water.last_sample = sample;
        apply_egw_underwater_to_fog(&mut fog, sample, true);
    }
}

/// `Update` (after `spawn_egw_world_system`): ensures newly spawned `.egwsurf` water brush batches
/// (from `egw_world::stock`) carry [`EgwWaterSurface`], [`NotShadowCaster`], translucent
/// [`AlphaMode::Blend`], [`Q3_FLAG_IS_WATER`], and [`Q3_GLOBAL_SCENE_TEXTURE_HANDLE`] (#152).
#[allow(clippy::type_complexity)]
pub fn upgrade_egw_water_brush_entities_system(
    mut commands: Commands,
    vfs_res: Option<Res<crate::render::MapVfsResource>>,
    mut q3_materials: Option<ResMut<Assets<Q3EnhancedMaterial>>>,
    added_brushes: Query<
        (Entity, &Name, &MeshMaterial3d<Q3EnhancedMaterial>),
        (Added<EgwWorldEntity>, Without<EgwWaterSurface>),
    >,
) {
    let shaders = vfs_res.as_deref().map(|v| v.shaders.as_ref());
    for (entity, name, mat_handle) in &added_brushes {
        let Some(rest) = name.as_str().strip_prefix("egw_brushes ") else {
            continue;
        };
        let shader = rest.rsplit_once(" [").map_or(rest, |(s, _)| s).trim();
        let def = shaders.and_then(|lib| lib.get(shader));
        if !is_egw_water_shader(shader, def) {
            continue;
        }
        commands
            .entity(entity)
            .insert((EgwWaterSurface, NotShadowCaster));
        if let Some(mats) = q3_materials.as_deref_mut()
            && let Some(mut mat) = mats.get_mut(&mat_handle.0)
        {
            mat.base.alpha_mode = AlphaMode::Blend;
            mat.base.double_sided = true;
            mat.base.cull_mode = None;
            if mat.base.base_color.alpha() >= 0.99 {
                mat.base.base_color = mat.base.base_color.with_alpha(0.78);
            }
            mat.extension.params.flags |= Q3_FLAG_IS_WATER | Q3_FLAG_GLOBAL_FOG;
            if def.is_none() {
                mat.extension.params.flags |= Q3_FLAG_HAS_TC_TURB;
            }
            mat.extension.global_scene_texture = Some(Q3_GLOBAL_SCENE_TEXTURE_HANDLE);
        }
    }
}

#[cfg(test)]
mod tests {
    use etgold_bsp::{EGW_FORMAT_VERSION, EgwBrushPlane};

    use super::*;

    fn water_brush(mins: [f32; 3], maxs: [f32; 3]) -> EgwCollisionBrush {
        EgwCollisionBrush {
            mins,
            maxs,
            contents: CONTENTS_WATER,
            planes: vec![EgwBrushPlane {
                normal: [0.0, 0.0, 1.0],
                dist: maxs[2],
                surface_flags: 0,
            }],
        }
    }

    #[test]
    fn water_shader_classification_and_opaque_water_partition() {
        let mut library = ShaderLibrary::new();
        let count = library.add_script(
            r#"
            textures/custom/pond
            {
                surfaceparm water
                surfaceparm trans
                {
                    map textures/custom/pond.tga
                    blendFunc blend
                }
            }
            textures/custom/stone_wall
            {
                {
                    map textures/custom/stone_wall.tga
                }
            }
            "#,
        );
        assert_eq!(count, 2);

        assert!(is_egw_water_shader(
            "textures/liquids_sd/siwa_water",
            library.get("textures/liquids_sd/siwa_water"),
        ));
        assert!(is_egw_water_shader(
            "textures/custom/pond",
            library.get("textures/custom/pond"),
        ));
        assert!(!is_egw_water_shader(
            "textures/custom/stone_wall",
            library.get("textures/custom/stone_wall"),
        ));

        let faces = vec![
            EgwBrushFace {
                brush: 0,
                plane: 0,
                shader: "textures/custom/stone_wall".to_owned(),
                s: [1.0, 0.0, 0.0, 0.0],
                t: [0.0, 1.0, 0.0, 0.0],
            },
            EgwBrushFace {
                brush: 1,
                plane: 4,
                shader: "textures/custom/pond".to_owned(),
                s: [1.0, 0.0, 0.0, 0.0],
                t: [0.0, -1.0, 0.0, 0.0],
            },
            EgwBrushFace {
                brush: 2,
                plane: 4,
                shader: "textures/liquids_sd/siwa_water".to_owned(),
                s: [1.0, 0.0, 0.0, 0.0],
                t: [0.0, -1.0, 0.0, 0.0],
            },
        ];
        let (opaque, water) = partition_egw_brush_faces(&faces, &library);
        assert_eq!(opaque.len(), 1);
        assert_eq!(opaque[0].brush, 0);
        assert_eq!(water.len(), 2);
        assert_eq!(water[0].brush, 1);
        assert_eq!(water[1].brush, 2);
    }

    #[test]
    fn water_material_sets_translucent_water_flags_and_scene_texture() {
        let settings = RenderSettings::default();
        let mat = build_egw_water_material(
            DEFAULT_EGW_WATER_SHADER,
            None,
            Handle::default(),
            None,
            &settings,
            Some(glam::Vec3::new(0.1, 0.35, 0.45)),
        );
        assert_eq!(mat.base.alpha_mode, AlphaMode::Blend);
        assert!(mat.base.double_sided);
        assert_eq!(mat.base.cull_mode, None);
        assert_ne!(mat.extension.params.flags & Q3_FLAG_IS_WATER, 0);
        assert_ne!(mat.extension.params.flags & Q3_FLAG_HAS_TC_TURB, 0);
        assert_eq!(
            mat.extension.global_scene_texture,
            Some(Q3_GLOBAL_SCENE_TEXTURE_HANDLE)
        );

        let mesh = build_egw_water_mesh([-512.0, -512.0], [512.0, 512.0], 96.0, 512.0, 1.0);
        assert_eq!(mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
        let Some(Indices::U16(idx)) = mesh.indices() else {
            panic!("expected U16 indices for 2x2 water mesh");
        };
        assert_eq!(idx.len(), 24);
        assert!(mesh.attribute(Mesh::ATTRIBUTE_TANGENT).is_some());
    }

    #[test]
    fn underwater_sampling_detects_submersion_and_converts_zup_surface_to_bevy_y() {
        let entity_string =
            r#"{ "classname" "worldspawn" "waterfogvars" "0.004 0.08 0.24 0.32" }"#.to_owned();
        let brush = water_brush([-512.0, -512.0, -200.0], [512.0, 512.0, 128.0]);
        let manifest = EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "lake_map".to_owned(),
            world_mins: [-2048.0, -2048.0, -512.0],
            world_maxs: [2048.0, 2048.0, 1024.0],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string,
            territory_links: Vec::new(),
            interior_lightmaps: Vec::new(),
            sun: Default::default(),
            probe_volume: None,
            command_map: None,
            tiles: Vec::new(),
            instances: Vec::new(),
            collision_brushes: vec![brush],
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: Vec::new(),
            materials: Vec::new(),
            grass_layers: Vec::new(),
        };

        let volumes = collect_egw_water_volumes(&manifest, None);
        assert_eq!(volumes.len(), 1);
        assert!((volumes[0].fog_density - 0.004).abs() < 1e-6);

        // Above water surface -> dry.
        assert_eq!(
            sample_egw_underwater_state(glam::Vec3::new(0.0, 0.0, 140.0), &volumes),
            None
        );
        // Outside XY bounds -> dry.
        assert_eq!(
            sample_egw_underwater_state(glam::Vec3::new(900.0, 0.0, 64.0), &volumes),
            None
        );
        // Below bottom_z -> outside water brush.
        assert_eq!(
            sample_egw_underwater_state(glam::Vec3::new(0.0, 0.0, -250.0), &volumes),
            None
        );

        // Submerged below water_z=128 -> detects water and maps Z-up 128 to Bevy Y=128.
        let sample = sample_egw_underwater_state(glam::Vec3::new(100.0, -50.0, 64.0), &volumes)
            .expect("camera is submerged");
        assert_eq!(sample.medium, SubmersionMedium::Water);
        assert_eq!(sample.water_surface_z_et, 128.0);
        assert_eq!(sample.water_surface_y, 128.0);
        assert!((sample.depth_below_surface - 64.0).abs() < 1e-5);

        let mut fog = GlobalFogState::default();
        apply_egw_underwater_to_fog(&mut fog, Some(sample), true);
        assert!(fog.has_liquid);
        assert!(fog.underwater);
        assert_eq!(fog.submersion_medium, SubmersionMedium::Water);
        assert_eq!(fog.water_surface_y, Some(128.0));
        assert!(matches!(
            fog.water,
            Some(FogSpec {
                mode: FogMode::Exponential { density },
                ..
            }) if (density - 0.004).abs() < 1e-6
        ));

        // Surfacing clears underwater state while keeping `has_liquid` true.
        apply_egw_underwater_to_fog(&mut fog, None, true);
        assert!(fog.has_liquid);
        assert!(!fog.underwater);
        assert_eq!(fog.submersion_medium, SubmersionMedium::None);
        assert_eq!(fog.water_surface_y, None);
    }

    #[test]
    fn underwater_system_survives_bsp_reset_and_clears_on_surface() {
        let vol = EgwWaterVolume::from_collision_brush(
            &water_brush([-512.0, -512.0, -128.0], [512.0, 512.0, 64.0]),
            DEFAULT_EGW_WATER_SHADER,
            DEFAULT_EGW_WATER_FOG_COLOR,
            0.003,
        )
        .expect("water volume");

        let mut app = App::new();
        app.insert_resource(EgwWaterState {
            volumes: vec![vol],
            last_sample: None,
        })
        .init_resource::<GlobalFogState>()
        .add_systems(Update, update_egw_underwater_fog_system);

        let cam = app
            .world_mut()
            .spawn((
                Camera3d::default(),
                Transform::from_translation(et_to_bevy_pos(glam::Vec3::new(0.0, 0.0, 32.0))),
            ))
            .id();

        app.update();
        assert!(app.world().resource::<GlobalFogState>().underwater);
        assert_eq!(
            app.world().resource::<GlobalFogState>().water_surface_y,
            Some(64.0)
        );

        // Simulate BSP `fog::update_underwater_system` resetting `underwater` on frame 2 while
        // the camera remains submerged in the `.egw` volume.
        app.world_mut().resource_mut::<GlobalFogState>().underwater = false;
        app.update();
        assert!(
            app.world().resource::<GlobalFogState>().underwater,
            "egw underwater system must restore underwater state while still submerged"
        );

        // Move camera above water_z=64 -> clears underwater state.
        app.world_mut()
            .get_mut::<Transform>(cam)
            .unwrap()
            .translation = et_to_bevy_pos(glam::Vec3::new(0.0, 0.0, 96.0));
        app.update();
        assert!(!app.world().resource::<GlobalFogState>().underwater);
        assert_eq!(
            app.world().resource::<GlobalFogState>().water_surface_y,
            None
        );
    }

    #[test]
    fn upgrade_egw_water_brush_entities_upgrades_only_water_shaders() {
        let mut app = App::new();
        app.init_resource::<Assets<Q3EnhancedMaterial>>()
            .add_systems(Update, upgrade_egw_water_brush_entities_system);

        let water_mat = app
            .world_mut()
            .resource_mut::<Assets<Q3EnhancedMaterial>>()
            .add(Q3EnhancedMaterial::default());
        let stone_mat = app
            .world_mut()
            .resource_mut::<Assets<Q3EnhancedMaterial>>()
            .add(Q3EnhancedMaterial::default());

        let water_ent = app
            .world_mut()
            .spawn((
                Name::new("egw_brushes textures/liquids_sd/siwa_water [0,0]"),
                EgwWorldEntity,
                MeshMaterial3d(water_mat.clone()),
            ))
            .id();
        let stone_ent = app
            .world_mut()
            .spawn((
                Name::new("egw_brushes textures/stone/wall_a [0,0]"),
                EgwWorldEntity,
                MeshMaterial3d(stone_mat.clone()),
            ))
            .id();

        app.update();

        assert!(app.world().get::<EgwWaterSurface>(water_ent).is_some());
        assert!(app.world().get::<NotShadowCaster>(water_ent).is_some());
        assert!(app.world().get::<EgwWaterSurface>(stone_ent).is_none());

        let mats = app.world().resource::<Assets<Q3EnhancedMaterial>>();
        let upgraded = mats.get(&water_mat).expect("water material");
        assert_eq!(upgraded.base.alpha_mode, AlphaMode::Blend);
        assert_ne!(upgraded.extension.params.flags & Q3_FLAG_IS_WATER, 0);
        assert_eq!(
            upgraded.extension.global_scene_texture,
            Some(Q3_GLOBAL_SCENE_TEXTURE_HANDLE)
        );
        let untouched = mats.get(&stone_mat).expect("stone material");
        assert_eq!(untouched.extension.params.flags & Q3_FLAG_IS_WATER, 0);
    }
}

//! Client-side static `misc_gamemodel` entities (`SP_misc_gamemodel` / `CG_DrawMiscGamemodels`)
//! and `.md3` / `.mdc` LOD switching (`R_ComputeLOD`, `r_lodbias`, `r_lodscale`).

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use bevy::asset::{AssetId, RenderAssetUsages};
use bevy::camera::visibility::RenderLayers;
use bevy::ecs::system::SystemParam;
use bevy::light::NotShadowCaster;
use bevy::mesh::{Indices, PrimitiveTopology, VertexAttributeValues};
use bevy::prelude::*;
use etgold_bsp::{BspEntity, BspMap};
use etgold_models::lod::DEFAULT_LOD_SCALE;
use etgold_models::{Md3LodSet, angles_to_axis, compute_lod_at_depth};
use tracing::debug;

use super::bsp_loader::{LoadedMapAssets, MapVfsResource, PvsCluster, all_scene_layers};
use super::coords::et_to_bevy_pos;
use super::image_quality::RenderCvarState;
use super::lighting::{
    LIGHTGRID_DEFAULT_HULL_RADIUS, LightgridLit, LightgridTemplate, MapEntity,
    sample_lightgrid_volume_et_combined,
};
use super::material::{LightgridVariantKey, ModelMaterialCache, Q3EnhancedMaterial};
use super::missing_model::{MARKER_WIDTH, spawn_missing_model_marker};
use super::models::{
    ModelMaterial, Q3ModelAssetCtx, Q3ModelAssetParams, ResolvedStaticModel,
    ensure_valid_mesh_tangents, et_axis_to_bevy_rotation, et_scale_to_bevy,
    load_static_model_parts, tag_model_deform_entity,
};
use super::sky::SkyPortalCamera;

/// A static `misc_gamemodel` parsed from the BSP entity lump.
#[derive(Debug, Clone, PartialEq)]
pub struct MiscGameModelSpawn {
    /// Model path (`.md3`, `.mdc` fallback by magic).
    pub model: String,
    /// Optional `.skin` path from the entity's `"skin"` key.
    pub skin: Option<String>,
    /// Origin (ET Z-up).
    pub origin: glam::Vec3,
    /// `angles` or `(0, angle, 0)`.
    pub angles: glam::Vec3,
    /// `modelscale_vec` or uniform `modelscale`.
    pub scale: glam::Vec3,
}

/// Stock mounted MG42 model used when `misc_mg42` specifies no explicit `model` key.
const DEFAULT_MG42_MODEL: &str = "models/mapobjects/weapons_sd/mg42_b.md3";

/// `SP_script_mover` spawnflag bit 0 (`TRIGGERSPAWN`): mover starts hidden until triggered.
const SCRIPT_MOVER_TRIGGER_SPAWN: u32 = 1;

/// Controls whether offline `--map` viewer spawns initial-state previews of server-managed BSP
/// props (`misc_gamemodel` with `targetname`/`scriptname`/`spawnflags`, `script_mover` `model2`,
/// `props_decoration` `model2`, `misc_mg42`). Live server connections and demo playback always
/// disable and despawn these previews so snapshots never duplicate them.
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
pub struct OfflineScriptedPreviewConfig {
    /// Spawn initial-state scripted entity previews when offline (default: `true`).
    pub enabled: bool,
}

impl Default for OfflineScriptedPreviewConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// Marker for offline-only initial-state previews of server-managed BSP props.
/// Never spawned during live server or demo sessions, and despawned automatically if a live
/// session or demo starts.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct OfflineScriptedPreview;

fn entity_scale(ent: &BspEntity) -> glam::Vec3 {
    ent.get_vec3("modelscale_vec")
        .or_else(|| ent.get_f32("modelscale").map(glam::Vec3::splat))
        .unwrap_or(glam::Vec3::ONE)
}

fn non_inline_model(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|m| !m.is_empty() && !m.starts_with('*'))
        .map(str::to_owned)
}

/// `SP_misc_gamemodel`: entities with `targetname`, `scriptname` or `spawnflags` are left to the
/// server (they arrive as `ET_GAMEMODEL`); everything else is drawn client-side.
#[must_use]
fn misc_gamemodel_from_entity(ent: &BspEntity) -> Option<MiscGameModelSpawn> {
    if !ent
        .classname()
        .is_some_and(|c| c.eq_ignore_ascii_case("misc_gamemodel"))
    {
        return None;
    }
    if ["targetname", "scriptname", "spawnflags"]
        .iter()
        .any(|k| ent.get(k).is_some())
    {
        return None;
    }
    let model = ent.get("model").filter(|m| !m.is_empty())?.to_owned();
    let skin = ent.get("skin").filter(|s| !s.is_empty()).map(str::to_owned);
    Some(MiscGameModelSpawn {
        model,
        skin,
        origin: ent.origin().unwrap_or(glam::Vec3::ZERO),
        angles: ent.angles().unwrap_or(glam::Vec3::ZERO),
        scale: entity_scale(ent),
    })
}

/// All client-side `misc_gamemodel`s of a map.
#[must_use]
pub fn extract_misc_gamemodels(bsp: &BspMap) -> Vec<MiscGameModelSpawn> {
    bsp.entities
        .iter()
        .filter_map(misc_gamemodel_from_entity)
        .collect()
}

/// Extracts an offline-only initial-state preview for server-managed BSP prop entities that
/// normally arrive via server snapshots (`ET_GAMEMODEL`, `script_mover` `model2`,
/// `props_decoration` `model2`, `misc_mg42`). Strictly disjoint from
/// [`misc_gamemodel_from_entity`] so static client-side props are never duplicated.
#[must_use]
fn offline_scripted_preview_from_entity(ent: &BspEntity) -> Option<MiscGameModelSpawn> {
    offline_scripted_preview_from_entity_inner(ent, true)
}

fn offline_scripted_preview_from_entity_inner(
    ent: &BspEntity,
    respect_trigger_spawn: bool,
) -> Option<MiscGameModelSpawn> {
    let class = ent.classname()?;
    let model = if class.eq_ignore_ascii_case("misc_gamemodel") {
        let is_server_managed = ["targetname", "scriptname", "spawnflags"]
            .iter()
            .any(|k| ent.get(k).is_some());
        if !is_server_managed {
            return None;
        }
        non_inline_model(ent.get("model"))?
    } else if class.eq_ignore_ascii_case("script_mover") {
        if respect_trigger_spawn {
            let spawnflags = ent
                .get("spawnflags")
                .and_then(|s| s.trim().parse::<u32>().ok())
                .unwrap_or(0);
            if spawnflags & SCRIPT_MOVER_TRIGGER_SPAWN != 0 {
                return None;
            }
        }
        non_inline_model(ent.get("model2"))?
    } else if class.eq_ignore_ascii_case("props_decoration") {
        non_inline_model(ent.get("model2"))?
    } else if class.eq_ignore_ascii_case("misc_mg42") {
        non_inline_model(ent.get("model")).unwrap_or_else(|| DEFAULT_MG42_MODEL.to_owned())
    } else {
        return None;
    };
    let skin = ent.get("skin").filter(|s| !s.is_empty()).map(str::to_owned);
    Some(MiscGameModelSpawn {
        model,
        skin,
        origin: ent.origin().unwrap_or(glam::Vec3::ZERO),
        angles: ent.angles().unwrap_or(glam::Vec3::ZERO),
        scale: entity_scale(ent),
    })
}

/// All offline-only scripted prop previews of a map.
#[must_use]
fn extract_offline_scripted_preview_models(bsp: &BspMap) -> Vec<MiscGameModelSpawn> {
    bsp.entities
        .iter()
        .filter_map(offline_scripted_preview_from_entity)
        .collect()
}

/// All offline-only scripted prop previews of a map with resolved initial-state positions,
/// rotations, tag attachments, and visibility from BSP spawnflags and `maps/<map>.script`.
#[must_use]
fn extract_offline_scripted_preview_models_with_state(
    bsp: &BspMap,
    initial_state: &super::map_script::MapScriptInitialState,
) -> Vec<MiscGameModelSpawn> {
    bsp.entities
        .iter()
        .enumerate()
        .filter_map(|(idx, ent)| {
            let mut spawn = offline_scripted_preview_from_entity_inner(ent, false)?;
            if let Some(resolved) = initial_state.entity(idx) {
                if !resolved.visible {
                    return None;
                }
                spawn.origin = resolved.origin;
                spawn.angles = resolved.angles;
            }
            Some(spawn)
        })
        .collect()
}

/// `r_lodbias` / `r_lodscale`.
#[derive(Resource, Debug, Clone, Copy, PartialEq)]
pub struct ModelLodSettings {
    /// `r_lodbias` (added to the computed LOD).
    pub lod_bias: i32,
    /// `r_lodscale` (capped at 20).
    pub lod_scale: f32,
}

impl Default for ModelLodSettings {
    fn default() -> Self {
        Self {
            lod_bias: 0,
            lod_scale: DEFAULT_LOD_SCALE,
        }
    }
}

/// Mirrors `r_lodbias` / `r_lodscale` ([`RenderCvarState`]) into [`ModelLodSettings`],
/// touching the resource only when a value changed.
pub fn sync_model_lod_settings_system(
    cvars: Res<RenderCvarState>,
    mut settings: ResMut<ModelLodSettings>,
) {
    if !cvars.is_changed() {
        return;
    }
    let next = ModelLodSettings {
        lod_bias: cvars.lod_bias,
        lod_scale: cvars.lod_scale,
    };
    if *settings != next {
        *settings = next;
    }
}

/// A model root whose children are one entity per LOD (`levels[0]` = full detail).
#[derive(Component, Debug, Clone, PartialEq)]
pub struct ModelLods {
    /// Child entity per LOD.
    pub levels: Vec<Entity>,
    /// World-space bounding radius (frame 0, scaled).
    pub radius: f32,
    /// Currently visible LOD.
    pub active: usize,
}

/// Marker for client-side `misc_gamemodel` roots.
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct MiscGameModel {
    /// Model path.
    pub model: String,
}

/// Shared per-path static model parts (built once per map, `.md3`/`.mdc` or `.glb` override).
type LodParts = Arc<ResolvedStaticModel>;

fn load_lod_parts_with_skin(
    path: &str,
    prefetched: Option<Arc<Md3LodSet>>,
    skin_path: Option<&str>,
    model_overrides: bool,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Option<LodParts> {
    let vfs = ctx.vfs?;
    let skin = skin_path
        .and_then(|sp| vfs.read_string(sp).ok())
        .and_then(|txt| etgold_models::SkinMapping::parse(&txt).ok());
    load_static_model_parts(path, prefetched, skin.as_ref(), None, model_overrides, ctx)
        .map(Arc::new)
}

/// [`LodParts`] of `path` + optional `.skin`, loaded once per map into `cache`.
fn cached_lod_parts(
    cache: &mut HashMap<String, Option<LodParts>>,
    prefetched: &HashMap<String, Arc<Md3LodSet>>,
    path: &str,
    skin_path: Option<&str>,
    model_overrides: bool,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Option<LodParts> {
    let lower = path.to_ascii_lowercase();
    let mut key = lower.clone();
    if let Some(skin) = skin_path {
        key.push('#');
        key.push_str(&skin.to_ascii_lowercase());
    }
    cache
        .entry(key)
        .or_insert_with(|| {
            let pre = prefetched.get(&lower).cloned();
            load_lod_parts_with_skin(path, pre, skin_path, model_overrides, ctx)
        })
        .clone()
}

/// Lightgrid sample of a static model placed at an ET origin.
#[derive(Clone, Copy)]
struct GameModelLight {
    quantized: [u8; 3],
    flat_key: LightgridVariantKey,
    /// Directional key without hull gradient (merged batches share `Transform::IDENTITY`).
    q3_merged_key: LightgridVariantKey,
    /// Directional key with the full 3D hull irradiance gradient (unmerged props).
    q3_hull_key: LightgridVariantKey,
}

impl GameModelLight {
    fn sample(bsp: &BspMap, origin: glam::Vec3) -> Self {
        let (tint, vol_sample) = sample_lightgrid_volume_et_combined(bsp, origin);
        let quantized = super::lighting::quantize_lightgrid_color(tint);
        let flat_key = LightgridVariantKey::Flat(quantized);
        Self {
            quantized,
            flat_key,
            q3_merged_key: vol_sample.map_or(flat_key, |vol| {
                LightgridVariantKey::directional(vol.ambient, vol.directed, vol.dir_bevy)
            }),
            q3_hull_key: vol_sample.map_or(flat_key, |vol| {
                LightgridVariantKey::directional_with_gradient(
                    vol.ambient,
                    vol.directed,
                    vol.dir_bevy,
                    vol.gradient_bevy,
                    LIGHTGRID_DEFAULT_HULL_RADIUS,
                )
            }),
        }
    }
}

/// Spawns a (possibly multi-LOD) model root at `transform`; models that fail to load get the
/// "ERROR" marker (#27). `scale` is the ET-space model scale used for the LOD radius. Lit surfaces
/// start on the shared [`ModelMaterialCache`] lightgrid variant and carry [`LightgridTemplate`]
/// under a root [`LightgridLit`], so `update_dynamic_lightgrid_system` can switch them between
/// flat and directional lightgrid shading with no per-frame work while stationary.
#[allow(clippy::too_many_arguments)]
fn spawn_md3_lod_model(
    commands: &mut Commands,
    ctx: &mut Q3ModelAssetCtx<'_>,
    parts: Option<LodParts>,
    path: &str,
    transform: Transform,
    scale: glam::Vec3,
    light: GameModelLight,
    use_directional: bool,
) -> Entity {
    let root = commands
        .spawn((
            Name::new(format!("Model {path}")),
            transform,
            Visibility::Inherited,
        ))
        .id();
    match parts {
        Some(parts) => {
            let lod_parts = &parts.lods;
            let has_multiple_lods = lod_parts.len() > 1;
            let mut levels = Vec::with_capacity(if has_multiple_lods {
                lod_parts.len()
            } else {
                0
            });
            let mut any_lit = false;
            for (lod, meshes) in lod_parts.iter().enumerate() {
                let parent = if has_multiple_lods {
                    let level = commands
                        .spawn((
                            Transform::IDENTITY,
                            if lod == 0 {
                                Visibility::Inherited
                            } else {
                                Visibility::Hidden
                            },
                            ChildOf(root),
                        ))
                        .id();
                    levels.push(level);
                    level
                } else {
                    root
                };
                for (mesh, template) in meshes {
                    let receives_lg = template.receives_lightgrid(ctx.materials, ctx.q3_materials);
                    let material = match ctx.material_cache.as_deref_mut() {
                        Some(model_cache) if receives_lg => template.lightgrid_variant(
                            light.flat_key,
                            light.q3_hull_key,
                            model_cache,
                            ctx.materials,
                            ctx.q3_materials,
                            ctx.material_animations,
                        ),
                        _ => template.clone(),
                    };
                    let child = material.spawn_child(
                        commands,
                        mesh.clone(),
                        Transform::IDENTITY,
                        parent,
                        false,
                        None,
                    );
                    // Explicit initial layer keeps `tag_secondary_view_layers_system` from
                    // bypassing per-view PVS culling; `sync_pvs_hierarchy_layers_system` updates
                    // this in place from the root's PVS layers.
                    commands.entity(child).insert(RenderLayers::layer(0));
                    tag_model_deform_entity(commands, child, mesh, ctx.material_animations);
                    if receives_lg {
                        any_lit = true;
                        commands
                            .entity(child)
                            .insert(LightgridTemplate(template.clone()));
                    }
                }
            }
            if any_lit {
                commands.entity(root).insert(LightgridLit::with_keys(
                    light.quantized,
                    use_directional,
                    (light.flat_key, light.q3_hull_key),
                ));
            }
            if levels.len() >= 2 {
                commands.entity(root).insert(ModelLods {
                    levels,
                    radius: parts.radius(scale),
                    active: 0,
                });
            }
        }
        None => {
            let marker =
                spawn_missing_model_marker(commands, ctx, root, Transform::IDENTITY, MARKER_WIDTH);
            commands.entity(marker).insert(RenderLayers::layer(0));
        }
    }
    root
}

/// Bevy transform for an ET origin / angles / model scale.
#[must_use]
fn et_model_transform(origin: glam::Vec3, angles: glam::Vec3, scale: glam::Vec3) -> Transform {
    Transform {
        translation: et_to_bevy_pos(origin),
        rotation: et_axis_to_bevy_rotation(angles_to_axis(angles)),
        scale: et_scale_to_bevy(scale),
    }
}

/// Hashable identity of a resolved [`ModelMaterial`] for static `misc_gamemodel` batching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum StaticGameModelMatKey {
    Standard(AssetId<StandardMaterial>),
    Enhanced(AssetId<Q3EnhancedMaterial>),
}

impl StaticGameModelMatKey {
    fn from_material(mat: &ModelMaterial) -> Self {
        match mat {
            ModelMaterial::Standard(h) => Self::Standard(h.id()),
            ModelMaterial::Enhanced(h) => Self::Enhanced(h.id()),
        }
    }
}

/// One static single-LOD `misc_gamemodel` surface queued for optional mesh merging.
struct StaticGameModelSurface {
    mesh: Handle<Mesh>,
    transform: Transform,
    cluster: i32,
    model_path: String,
    template: ModelMaterial,
    receives_lg: bool,
    light: GameModelLight,
}

/// Bucket of static `misc_gamemodel` surfaces sharing a `(cell, material, unclustered)` key.
struct StaticGameModelBucket {
    material: ModelMaterial,
    entries: Vec<StaticGameModelSurface>,
}

fn is_static_batchable_material(
    mat: &ModelMaterial,
    std_mats: &Assets<StandardMaterial>,
    q3_mats: &Assets<Q3EnhancedMaterial>,
) -> bool {
    let alpha = match mat {
        ModelMaterial::Standard(h) => std_mats.get(h).map(|m| m.alpha_mode),
        ModelMaterial::Enhanced(h) => q3_mats.get(h).map(|m| m.base.alpha_mode),
    };
    matches!(alpha, Some(AlphaMode::Opaque | AlphaMode::Mask(_)))
}

fn material_has_normal_map(
    mat: &ModelMaterial,
    std_mats: &Assets<StandardMaterial>,
    q3_mats: &Assets<Q3EnhancedMaterial>,
) -> bool {
    match mat {
        ModelMaterial::Standard(h) => std_mats
            .get(h)
            .is_some_and(|m| m.normal_map_texture.is_some()),
        ModelMaterial::Enhanced(h) => q3_mats
            .get(h)
            .is_some_and(|m| m.base.normal_map_texture.is_some()),
    }
}

/// Merges `>= 2` static MD3/MDC/GLB surface instances into a single GPU-only Bevy [`Mesh`], baking
/// each instance's world [`Transform`] into positions and normals.
fn merge_static_gamemodel_meshes(
    entries: &[StaticGameModelSurface],
    meshes: &Assets<Mesh>,
    needs_tangents: bool,
) -> Option<(Mesh, PvsCluster)> {
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut uvs: Vec<[f32; 2]> = Vec::new();
    let mut colors: Vec<[f32; 4]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut clusters: BTreeSet<i32> = BTreeSet::new();

    for entry in entries {
        let mesh = meshes.get(&entry.mesh)?;
        let Some(VertexAttributeValues::Float32x3(src_pos)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            return None;
        };
        let Some(VertexAttributeValues::Float32x3(src_norm)) =
            mesh.attribute(Mesh::ATTRIBUTE_NORMAL)
        else {
            return None;
        };
        let Some(VertexAttributeValues::Float32x2(src_uv)) = mesh.attribute(Mesh::ATTRIBUTE_UV_0)
        else {
            return None;
        };
        let src_col = match mesh.attribute(Mesh::ATTRIBUTE_COLOR) {
            Some(VertexAttributeValues::Float32x4(c)) if c.len() == src_pos.len() => Some(c),
            _ => None,
        };
        let src_indices = mesh.indices()?;
        let base = u32::try_from(positions.len()).ok()?;
        let added = u32::try_from(src_pos.len()).ok()?;
        base.checked_add(added)?;

        let affine = entry.transform.compute_affine();
        let det = affine.matrix3.determinant();
        let flip_winding = det < 0.0;
        let normal_mat = if det.abs() > 1e-8 {
            affine.matrix3.inverse().transpose()
        } else {
            Mat3A::from_quat(entry.transform.rotation)
        };

        for (i, (&p, &n)) in src_pos.iter().zip(src_norm.iter()).enumerate() {
            let wp = affine.transform_point3(Vec3::from_array(p));
            let wn = (normal_mat * Vec3::from_array(n)).normalize_or_zero();
            positions.push(wp.to_array());
            normals.push(wn.to_array());
            uvs.push(src_uv[i]);
            colors.push(src_col.map_or([1.0; 4], |c| c[i]));
        }

        let mut iter = src_indices.iter();
        while let (Some(a), Some(b), Some(c)) = (iter.next(), iter.next(), iter.next()) {
            let a = base + a as u32;
            let b = base + b as u32;
            let c = base + c as u32;
            if flip_winding {
                indices.extend_from_slice(&[a, c, b]);
            } else {
                indices.extend_from_slice(&[a, b, c]);
            }
        }
        if entry.cluster >= 0 {
            clusters.insert(entry.cluster);
        }
    }

    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    let vert_count = positions.len();
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, colors);
    if vert_count <= usize::from(u16::MAX) {
        mesh.insert_indices(Indices::U16(
            indices.into_iter().map(|i| i as u16).collect(),
        ));
    } else {
        mesh.insert_indices(Indices::U32(indices));
    }
    if needs_tangents {
        ensure_valid_mesh_tangents(&mut mesh);
    }
    Some((
        mesh,
        PvsCluster::from_clusters(clusters.into_iter().collect()),
    ))
}

/// Session and preview state checked by [`spawn_misc_gamemodels_system`] so offline-only
/// initial-state scripted prop previews never spawn alongside (or survive into) live server or
/// demo sessions.
#[derive(SystemParam)]
pub struct OfflinePreviewParams<'w, 's> {
    session: Option<Res<'w, crate::bridge::ClientGameSession>>,
    demo: Option<Res<'w, crate::demo_play::DemoPlayback>>,
    live_frame: Option<Res<'w, crate::bridge::net_loop::LiveFrame>>,
    config: Option<Res<'w, OfflineScriptedPreviewConfig>>,
    existing: Query<'w, 's, Entity, With<OfflineScriptedPreview>>,
}

impl OfflinePreviewParams<'_, '_> {
    fn is_live_or_demo(&self) -> bool {
        self.session
            .as_deref()
            .is_some_and(crate::bridge::ClientGameSession::is_connected)
            || self
                .demo
                .as_deref()
                .is_some_and(crate::demo_play::DemoPlayback::active)
            || self
                .live_frame
                .as_deref()
                .is_some_and(|f| f.active && !f.synthetic)
    }

    fn should_spawn(&self) -> bool {
        !self.is_live_or_demo() && self.config.as_deref().is_none_or(|c| c.enabled)
    }
}

/// Spawns client-side `misc_gamemodel`s when a new BSP is loaded (tagged [`MapEntity`] so the
/// map loader despawns them on the next map change).
///
/// Static single-LOD, non-deformed, opaque/alpha-masked surfaces sharing the same resolved
/// material and 4096-unit spatial cell are merged into one static mesh per bucket (e.g. cutting
/// `goldrush`'s 217 street-lamp entities down to a handful of draw calls).
///
/// When offline (not connected to a server and not playing a demo) and
/// [`OfflineScriptedPreviewConfig`] is enabled, also spawns initial-state previews of
/// server-managed BSP props tagged with [`OfflineScriptedPreview`]. Any live session or demo
/// immediately despawns those previews so snapshots never duplicate them.
#[allow(clippy::too_many_arguments)]
pub fn spawn_misc_gamemodels_system(
    mut commands: Commands,
    loaded_map: Res<LoadedMapAssets>,
    vfs_res: Option<Res<MapVfsResource>>,
    render_cvars: Option<Res<RenderCvarState>>,
    mut assets: Q3ModelAssetParams,
    mut material_cache: ResMut<ModelMaterialCache>,
    offline_preview: OfflinePreviewParams<'_, '_>,
    existing_gamemodels: Query<Entity, With<MiscGameModel>>,
    mut last_bsp: Local<Option<usize>>,
    mut last_model_overrides: Local<Option<bool>>,
) {
    let allow_offline_preview = offline_preview.should_spawn();
    if !allow_offline_preview {
        for entity in &offline_preview.existing {
            commands.entity(entity).try_despawn();
        }
    }
    let model_overrides = render_cvars.as_deref().is_none_or(|c| c.model_overrides);
    let overrides_changed = *last_model_overrides != Some(model_overrides);
    if !loaded_map.is_changed() && !overrides_changed {
        return;
    }
    let Some(bsp) = loaded_map.bsp.as_ref() else {
        *last_bsp = None;
        *last_model_overrides = Some(model_overrides);
        return;
    };
    let ptr = Arc::as_ptr(bsp) as usize;
    let bsp_changed = *last_bsp != Some(ptr);
    if !bsp_changed && !overrides_changed {
        return;
    }
    if !bsp_changed && overrides_changed {
        for entity in &existing_gamemodels {
            commands.entity(entity).try_despawn();
        }
    }
    *last_bsp = Some(ptr);
    *last_model_overrides = Some(model_overrides);

    let spawns = extract_misc_gamemodels(bsp);
    let preview_spawns = if allow_offline_preview {
        match loaded_map.script_initial_state.as_deref() {
            Some(state) => extract_offline_scripted_preview_models_with_state(bsp, state),
            None => extract_offline_scripted_preview_models(bsp),
        }
    } else {
        Vec::new()
    };
    if spawns.is_empty() && preview_spawns.is_empty() {
        return;
    }
    let mut ctx = assets.ctx(vfs_res.as_deref(), Some(&mut material_cache));
    let mut cache: HashMap<String, Option<LodParts>> =
        HashMap::with_capacity(loaded_map.prefetched_gamemodels.len());
    let use_directional = !bsp.light_grid.is_empty();

    const STATIC_GM_CELL_SIZE: f32 = 4096.0;
    let mut static_buckets: HashMap<
        ([i32; 3], StaticGameModelMatKey, bool),
        StaticGameModelBucket,
    > = HashMap::new();
    let mut merged_instances = 0usize;
    let mut merged_batches = 0usize;

    for spawn in &spawns {
        let transform = et_model_transform(spawn.origin, spawn.angles, spawn.scale);
        let light = GameModelLight::sample(bsp, spawn.origin);
        let cluster = bsp.point_cluster(spawn.origin);
        let parts = cached_lod_parts(
            &mut cache,
            &loaded_map.prefetched_gamemodels,
            &spawn.model,
            spawn.skin.as_deref(),
            model_overrides,
            &mut ctx,
        );

        // Single-LOD models with only static opaque/masked non-deformed surfaces can merge
        // across repeated map placements sharing the same quantized lightgrid material.
        if let Some(parts) = parts.as_ref()
            && parts.lods.len() == 1
        {
            let surfaces = &parts.lods[0];
            let all_batchable = !surfaces.is_empty()
                && surfaces.iter().all(|(mesh, template)| {
                    !ctx.material_animations
                        .model_deforms
                        .contains_key(&mesh.id())
                        && is_static_batchable_material(template, ctx.materials, ctx.q3_materials)
                });
            if all_batchable {
                let cell = if spawn.origin.is_finite() {
                    [
                        (spawn.origin.x / STATIC_GM_CELL_SIZE).floor() as i32,
                        (spawn.origin.y / STATIC_GM_CELL_SIZE).floor() as i32,
                        (spawn.origin.z / STATIC_GM_CELL_SIZE).floor() as i32,
                    ]
                } else {
                    [0, 0, 0]
                };
                let unclustered = cluster < 0;
                for (mesh, template) in surfaces {
                    let receives_lg = template.receives_lightgrid(ctx.materials, ctx.q3_materials);
                    let material = match ctx.material_cache.as_deref_mut() {
                        Some(model_cache) if receives_lg => template.lightgrid_variant(
                            light.flat_key,
                            light.q3_merged_key,
                            model_cache,
                            ctx.materials,
                            ctx.q3_materials,
                            ctx.material_animations,
                        ),
                        _ => template.clone(),
                    };
                    let mat_key = StaticGameModelMatKey::from_material(&material);
                    let bucket = static_buckets
                        .entry((cell, mat_key, unclustered))
                        .or_insert_with(|| StaticGameModelBucket {
                            material,
                            entries: Vec::new(),
                        });
                    bucket.entries.push(StaticGameModelSurface {
                        mesh: mesh.clone(),
                        transform,
                        cluster,
                        model_path: spawn.model.clone(),
                        template: template.clone(),
                        receives_lg,
                        light,
                    });
                }
                continue;
            }
        }

        let root = spawn_md3_lod_model(
            &mut commands,
            &mut ctx,
            parts,
            &spawn.model,
            transform,
            spawn.scale,
            light,
            use_directional,
        );
        commands.entity(root).insert((
            MapEntity,
            PvsCluster::single(cluster),
            all_scene_layers(),
            MiscGameModel {
                model: spawn.model.clone(),
            },
        ));
    }

    for (_key, bucket) in static_buckets {
        let needs_tangents =
            material_has_normal_map(&bucket.material, ctx.materials, ctx.q3_materials);
        if bucket.entries.len() >= 2
            && let Some((merged_mesh, pvs)) =
                merge_static_gamemodel_meshes(&bucket.entries, ctx.meshes, needs_tangents)
        {
            let count = bucket.entries.len();
            let model_label = bucket.entries[0].model_path.clone();
            let mesh_handle = ctx.meshes.add(merged_mesh);
            let mut entity = commands.spawn((
                Name::new(format!("MiscGameModelBatch {model_label} x{count}")),
                Mesh3d(mesh_handle),
                Transform::IDENTITY,
                Visibility::Inherited,
                NotShadowCaster,
                MapEntity,
                pvs,
                all_scene_layers(),
                MiscGameModel { model: model_label },
            ));
            match &bucket.material {
                ModelMaterial::Standard(h) => {
                    entity.insert(MeshMaterial3d(h.clone()));
                }
                ModelMaterial::Enhanced(h) => {
                    entity.insert(MeshMaterial3d(h.clone()));
                }
            }
            merged_instances += count;
            merged_batches += 1;
        } else {
            for entry in bucket.entries {
                let root = commands
                    .spawn((
                        Name::new(format!("Model {}", entry.model_path)),
                        entry.transform,
                        Visibility::Inherited,
                        MapEntity,
                        PvsCluster::single(entry.cluster),
                        all_scene_layers(),
                        MiscGameModel {
                            model: entry.model_path,
                        },
                    ))
                    .id();
                let child = bucket.material.spawn_child(
                    &mut commands,
                    entry.mesh,
                    Transform::IDENTITY,
                    root,
                    false,
                    None,
                );
                commands.entity(child).insert(RenderLayers::layer(0));
                if entry.receives_lg {
                    commands
                        .entity(child)
                        .insert(LightgridTemplate(entry.template));
                    commands.entity(root).insert(LightgridLit::with_keys(
                        entry.light.quantized,
                        use_directional,
                        (entry.light.flat_key, entry.light.q3_merged_key),
                    ));
                }
            }
        }
    }

    let mut offline_previews = 0usize;
    for spawn in &preview_spawns {
        let parts = cached_lod_parts(
            &mut cache,
            &loaded_map.prefetched_gamemodels,
            &spawn.model,
            spawn.skin.as_deref(),
            model_overrides,
            &mut ctx,
        );
        // Optional offline previews degrade silently when a model is absent from the VFS rather
        // than placing magenta placeholder cubes in the scene.
        if parts.is_none() {
            continue;
        }
        let cluster = bsp.point_cluster(spawn.origin);
        let root = spawn_md3_lod_model(
            &mut commands,
            &mut ctx,
            parts,
            &spawn.model,
            et_model_transform(spawn.origin, spawn.angles, spawn.scale),
            spawn.scale,
            GameModelLight::sample(bsp, spawn.origin),
            use_directional,
        );
        commands.entity(root).insert((
            MapEntity,
            OfflineScriptedPreview,
            PvsCluster::single(cluster),
            all_scene_layers(),
            MiscGameModel {
                model: spawn.model.clone(),
            },
        ));
        offline_previews += 1;
    }

    debug!(
        count = spawns.len(),
        merged_instances, merged_batches, offline_previews, "spawned client-side misc_gamemodels"
    );
}

/// Picks the visible LOD of every [`ModelLods`] from the main camera (`R_ComputeLOD`).
///
/// `PostUpdate`, after transform propagation and before visibility propagation: uses
/// this frame's camera pose. Models hidden last frame (PVS-culled or under a hidden parent) are
/// skipped; models entirely behind the camera take their coarsest LOD
/// ([`compute_lod_at_depth`]). Skips the scan entirely when the camera pose, projection,
/// LOD settings, and spawned [`ModelLods`] set are unchanged.
#[allow(clippy::type_complexity)]
pub fn update_model_lods_system(
    settings: Res<ModelLodSettings>,
    cameras: Query<
        (&GlobalTransform, &Projection),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut model_sets: ParamSet<(
        Query<(
            Entity,
            &GlobalTransform,
            &mut ModelLods,
            Option<&InheritedVisibility>,
        )>,
        Query<(), Added<ModelLods>>,
    )>,
    mut visibility: Query<&mut Visibility>,
    mut last_pose: Local<Option<(Vec3, Vec3, f32)>>,
) {
    let Some((cam, projection)) = cameras.iter().next() else {
        return;
    };
    let proj_y = match projection {
        Projection::Perspective(p) => 1.0 / (p.fov * 0.5).tan().max(1e-4),
        _ => 1.0,
    };
    let cam_pos = cam.translation();
    let forward = *cam.forward();
    let any_added = !model_sets.p1().is_empty();
    if let Some((prev_pos, prev_fwd, prev_proj_y)) = *last_pose
        && !settings.is_changed()
        && !any_added
        && (cam_pos - prev_pos).length_squared() < 1e-6
        && (forward - prev_fwd).length_squared() < 1e-8
        && (proj_y - prev_proj_y).abs() < 1e-5
    {
        return;
    }
    *last_pose = Some((cam_pos, forward, proj_y));
    for (entity, transform, mut lods, inherited) in &mut model_sets.p0() {
        if lods.levels.len() < 2 {
            continue;
        }
        let hidden = inherited.is_some_and(|v| !v.get())
            || visibility
                .get(entity)
                .is_ok_and(|v| *v == Visibility::Hidden);
        if hidden {
            continue;
        }
        let depth = forward.dot(transform.translation() - cam_pos);
        let lod = compute_lod_at_depth(
            lods.radius,
            depth,
            proj_y,
            lods.levels.len(),
            settings.lod_scale,
            settings.lod_bias,
        );
        if lod == lods.active {
            continue;
        }
        for (i, &level) in lods.levels.iter().enumerate() {
            if let Ok(mut vis) = visibility.get_mut(level) {
                *vis = if i == lod {
                    Visibility::Inherited
                } else {
                    Visibility::Hidden
                };
            }
        }
        lods.active = lod;
    }
}

#[cfg(test)]
mod tests;

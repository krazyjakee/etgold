//! Client-side static `misc_gamemodel` entities (`SP_misc_gamemodel` / `CG_DrawMiscGamemodels`)
//! and `.md3` / `.mdc` LOD switching (`R_ComputeLOD`, `r_lodbias`, `r_lodscale`) (#81).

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
use tracing::{debug, warn};

use super::bsp_loader::{
    LoadedMapAssets, MapVfsResource, PvsCluster, TextureCache, all_scene_layers,
};
use super::coords::et_to_bevy_pos;
use super::image_quality::RenderCvarState;
use super::lighting::{
    LIGHTGRID_DEFAULT_HULL_RADIUS, LightgridLit, LightgridTemplate, MapEntity,
    sample_lightgrid_volume_et_combined,
};
use super::material::{
    LightgridVariantKey, ModelMaterialCache, Q3EnhancedMaterial, Q3MaterialAnimations,
};
use super::missing_model::{MARKER_WIDTH, spawn_missing_model_marker};
use super::models::{
    ModelMaterial, Q3ModelAssetCtx, et_axis_to_bevy_rotation, et_scale_to_bevy, md3_parts_q3,
    tag_model_deform_entity,
};
use super::presets::RenderSettings;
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
/// disable and despawn these previews so snapshots never duplicate them (#7).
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

/// Marker for offline-only initial-state previews of server-managed BSP props (#7).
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
pub fn misc_gamemodel_from_entity(ent: &BspEntity) -> Option<MiscGameModelSpawn> {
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
/// [`misc_gamemodel_from_entity`] so static client-side props are never duplicated (#7).
#[must_use]
pub fn offline_scripted_preview_from_entity(ent: &BspEntity) -> Option<MiscGameModelSpawn> {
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

/// All offline-only scripted prop previews of a map (#7).
#[must_use]
pub fn extract_offline_scripted_preview_models(bsp: &BspMap) -> Vec<MiscGameModelSpawn> {
    bsp.entities
        .iter()
        .filter_map(offline_scripted_preview_from_entity)
        .collect()
}

/// All offline-only scripted prop previews of a map with resolved initial-state positions,
/// rotations, tag attachments, and visibility from BSP spawnflags and `maps/<map>.script` (#7).
#[must_use]
pub fn extract_offline_scripted_preview_models_with_state(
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

/// Mirrors `r_lodbias` / `r_lodscale` ([`RenderCvarState`]) into [`ModelLodSettings`] (#213),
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

/// Shared per-path LOD parts (built once per map).
pub type LodParts = Arc<(Vec<Vec<(Handle<Mesh>, ModelMaterial)>>, Arc<Md3LodSet>)>;

/// LOD parts of a loaded model. Always `Some`: a model that loaded but has no drawable surface
/// (every surface `nodraw`) spawns nothing, while `None` from [`load_lod_parts_with_skin`] means
/// the model itself failed to load and gets the "ERROR" marker (#27).
fn build_lod_parts_with_skin(
    set: Arc<Md3LodSet>,
    skin: Option<&etgold_models::SkinMapping>,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Option<LodParts> {
    let mut parts: Vec<_> = set
        .lods
        .iter()
        .map(|m| md3_parts_q3(m, 0, skin, ctx))
        .collect();
    // A LOD without drawable surfaces would make the model vanish at that distance.
    if let Some(empty) = parts.iter().skip(1).position(Vec::is_empty) {
        parts.truncate(empty + 1);
    }
    Some(Arc::new((parts, set)))
}

fn build_lod_parts(set: Arc<Md3LodSet>, ctx: &mut Q3ModelAssetCtx<'_>) -> Option<LodParts> {
    build_lod_parts_with_skin(set, None, ctx)
}

fn load_lod_parts_with_skin(
    path: &str,
    skin_path: Option<&str>,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Option<LodParts> {
    let vfs = ctx.vfs?;
    let set = Md3LodSet::load_from_vfs(vfs, path)
        .map_err(|err| warn!(path, %err, "failed to load map model"))
        .ok()?;
    let skin = skin_path
        .and_then(|sp| vfs.read_string(sp).ok())
        .and_then(|txt| etgold_models::SkinMapping::parse(&txt).ok());
    build_lod_parts_with_skin(Arc::new(set), skin.as_ref(), ctx)
}

/// Spawn a (possibly multi-LOD) `.md3`/`.mdc` model root at `transform`; models that fail to
/// load get the "ERROR" marker (#27). `scale` is the ET-space model scale used for the LOD radius.
/// When `lightgrid_tint` is provided, each lit surface starts on the shared
/// [`ModelMaterialCache`] flat lightgrid variant (#206) and also carries [`LightgridTemplate`]
/// under a root [`LightgridLit`] so `update_dynamic_lightgrid_system` switches props live
/// between flat and Visual Lab directional BSP lightgrid shading (`r_expDirLightgrid`, #189)
/// with zero per-frame work while stationary.
#[allow(clippy::too_many_arguments)]
pub fn spawn_md3_lod_model(
    commands: &mut Commands,
    ctx: &mut Q3ModelAssetCtx<'_>,
    cache: &mut HashMap<String, Option<LodParts>>,
    path: &str,
    transform: Transform,
    scale: glam::Vec3,
    lightgrid_tint: Option<Color>,
) -> Entity {
    spawn_md3_lod_model_with_skin(
        commands,
        ctx,
        cache,
        path,
        None,
        transform,
        scale,
        lightgrid_tint,
    )
}

#[allow(clippy::too_many_arguments)]
fn spawn_md3_lod_model_with_skin(
    commands: &mut Commands,
    ctx: &mut Q3ModelAssetCtx<'_>,
    cache: &mut HashMap<String, Option<LodParts>>,
    path: &str,
    skin_path: Option<&str>,
    transform: Transform,
    scale: glam::Vec3,
    lightgrid_tint: Option<Color>,
) -> Entity {
    let key = lightgrid_tint.map(LightgridVariantKey::flat);
    spawn_md3_lod_model_inner(
        commands, ctx, cache, path, skin_path, transform, scale, key, key, false, None,
    )
}

#[allow(clippy::too_many_arguments)]
fn spawn_md3_lod_model_inner(
    commands: &mut Commands,
    ctx: &mut Q3ModelAssetCtx<'_>,
    cache: &mut HashMap<String, Option<LodParts>>,
    path: &str,
    skin_path: Option<&str>,
    transform: Transform,
    scale: glam::Vec3,
    flat_key: Option<LightgridVariantKey>,
    q3_key: Option<LightgridVariantKey>,
    use_directional: bool,
    flat_quantized: Option<[u8; 3]>,
) -> Entity {
    let cache_key = match skin_path {
        Some(skin) => format!(
            "{}#{}",
            path.to_ascii_lowercase(),
            skin.to_ascii_lowercase()
        ),
        None => path.to_ascii_lowercase(),
    };
    let parts = cache
        .entry(cache_key)
        .or_insert_with(|| load_lod_parts_with_skin(path, skin_path, ctx))
        .clone();

    let root = commands
        .spawn((
            Name::new(format!("Model {path}")),
            transform,
            Visibility::Inherited,
        ))
        .id();
    match parts {
        Some(parts) => {
            let (lod_parts, set) = &*parts;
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
                    let receives_lg = flat_key.is_some()
                        && template.receives_lightgrid(ctx.materials, ctx.q3_materials);
                    let material = match (flat_key, q3_key, ctx.material_cache.as_deref_mut()) {
                        (Some(fk), Some(qk), Some(model_cache)) if receives_lg => template
                            .lightgrid_variant(
                                fk,
                                qk,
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
                    // this in place from the root's PVS layers (#357).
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
                let lit = match (flat_quantized, flat_key, q3_key) {
                    (Some(q), Some(fk), Some(qk)) => {
                        LightgridLit::with_keys(q, use_directional, (fk, qk))
                    }
                    _ => LightgridLit::new(),
                };
                commands.entity(root).insert(lit);
            }
            if levels.len() >= 2 {
                commands.entity(root).insert(ModelLods {
                    levels,
                    radius: set.radius(0, scale),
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
pub fn et_model_transform(origin: glam::Vec3, angles: glam::Vec3, scale: glam::Vec3) -> Transform {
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
    flat_key: LightgridVariantKey,
    q3_key: LightgridVariantKey,
    quantized: [u8; 3],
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

/// Merges `>= 2` static MD3/MDC surface instances into a single GPU-only Bevy [`Mesh`], baking
/// each instance's world [`Transform`] into positions and normals.
fn merge_static_gamemodel_meshes(
    entries: &[StaticGameModelSurface],
    meshes: &Assets<Mesh>,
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
    Some((
        mesh,
        PvsCluster::from_clusters(clusters.into_iter().collect()),
    ))
}

/// Session and preview state checked by [`spawn_misc_gamemodels_system`] so offline-only
/// initial-state scripted prop previews never spawn alongside (or survive into) live server or
/// demo sessions (#7).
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
            || self.live_frame.as_deref().is_some_and(|f| f.active)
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
/// immediately despawns those previews so snapshots never duplicate them (#7).
#[allow(clippy::too_many_arguments)]
pub fn spawn_misc_gamemodels_system(
    mut commands: Commands,
    loaded_map: Res<LoadedMapAssets>,
    vfs_res: Option<Res<MapVfsResource>>,
    settings: Res<RenderSettings>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut q3_materials: ResMut<Assets<Q3EnhancedMaterial>>,
    mut material_animations: ResMut<Q3MaterialAnimations>,
    mut images: ResMut<Assets<Image>>,
    mut textures: ResMut<TextureCache>,
    mut material_cache: ResMut<ModelMaterialCache>,
    offline_preview: OfflinePreviewParams<'_, '_>,
    mut last_bsp: Local<Option<usize>>,
) {
    let allow_offline_preview = offline_preview.should_spawn();
    if !allow_offline_preview {
        for entity in &offline_preview.existing {
            commands.entity(entity).despawn();
        }
    }
    if !loaded_map.is_changed() {
        return;
    }
    let Some(bsp) = loaded_map.bsp.as_ref() else {
        return;
    };
    let ptr = Arc::as_ptr(bsp) as usize;
    if *last_bsp == Some(ptr) {
        return;
    }
    *last_bsp = Some(ptr);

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
    let mut ctx = Q3ModelAssetCtx {
        meshes: &mut meshes,
        materials: &mut materials,
        q3_materials: &mut q3_materials,
        material_animations: &mut material_animations,
        images: &mut images,
        textures: &mut textures,
        vfs: vfs_res.as_ref().map(|r| &*r.vfs),
        shaders: vfs_res.as_ref().map(|r| &*r.shaders),
        settings: &settings,
        material_cache: Some(&mut *material_cache),
    };
    let mut cache: HashMap<String, Option<LodParts>> = loaded_map
        .prefetched_gamemodels
        .iter()
        .map(|(lower, set)| (lower.clone(), build_lod_parts(Arc::clone(set), &mut ctx)))
        .collect();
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
        let (tint, vol_sample) = sample_lightgrid_volume_et_combined(bsp, spawn.origin);
        let quantized = super::lighting::quantize_lightgrid_color(tint);
        let flat_key = LightgridVariantKey::Flat(quantized);
        // Merged multi-instance batches share `Transform::IDENTITY`, so keep zero hull gradient on
        // merged static buckets while unmerged multi-LOD props (Radar dishes, cranes, vehicles)
        // receive the full 3D spatial irradiance gradient (#12).
        let q3_merged_key = vol_sample.map_or(flat_key, |vol| {
            LightgridVariantKey::directional(vol.ambient, vol.directed, vol.dir_bevy)
        });
        let q3_hull_key = vol_sample.map_or(flat_key, |vol| {
            LightgridVariantKey::directional_with_gradient(
                vol.ambient,
                vol.directed,
                vol.dir_bevy,
                vol.gradient_bevy,
                LIGHTGRID_DEFAULT_HULL_RADIUS,
            )
        });
        let cluster = bsp.point_cluster(spawn.origin);

        let cache_key = match spawn.skin.as_deref() {
            Some(skin) => format!(
                "{}#{}",
                spawn.model.to_ascii_lowercase(),
                skin.to_ascii_lowercase()
            ),
            None => spawn.model.to_ascii_lowercase(),
        };
        let parts = cache
            .entry(cache_key)
            .or_insert_with(|| {
                load_lod_parts_with_skin(&spawn.model, spawn.skin.as_deref(), &mut ctx)
            })
            .clone();

        // Single-LOD models with only static opaque/masked non-deformed surfaces can merge
        // across repeated map placements sharing the same quantized lightgrid material.
        if let Some(parts) = parts.as_ref()
            && parts.0.len() == 1
        {
            let surfaces = &parts.0[0];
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
                            flat_key,
                            q3_merged_key,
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
                        flat_key,
                        q3_key: q3_merged_key,
                        quantized,
                    });
                }
                continue;
            }
        }

        let root = spawn_md3_lod_model_inner(
            &mut commands,
            &mut ctx,
            &mut cache,
            &spawn.model,
            spawn.skin.as_deref(),
            transform,
            spawn.scale,
            Some(flat_key),
            Some(q3_hull_key),
            use_directional,
            Some(quantized),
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
        if bucket.entries.len() >= 2
            && let Some((merged_mesh, pvs)) =
                merge_static_gamemodel_meshes(&bucket.entries, ctx.meshes)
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
                        entry.quantized,
                        use_directional,
                        (entry.flat_key, entry.q3_key),
                    ));
                }
            }
        }
    }

    let mut offline_previews = 0usize;
    for spawn in &preview_spawns {
        let cache_key = match spawn.skin.as_deref() {
            Some(skin) => format!(
                "{}#{}",
                spawn.model.to_ascii_lowercase(),
                skin.to_ascii_lowercase()
            ),
            None => spawn.model.to_ascii_lowercase(),
        };
        let has_model = cache
            .entry(cache_key)
            .or_insert_with(|| {
                load_lod_parts_with_skin(&spawn.model, spawn.skin.as_deref(), &mut ctx)
            })
            .is_some();
        // Optional offline previews degrade silently when a model is absent from the VFS rather
        // than placing magenta placeholder cubes in the scene.
        if !has_model {
            continue;
        }
        let transform = et_model_transform(spawn.origin, spawn.angles, spawn.scale);
        let (tint, vol_sample) = sample_lightgrid_volume_et_combined(bsp, spawn.origin);
        let quantized = super::lighting::quantize_lightgrid_color(tint);
        let flat_key = LightgridVariantKey::Flat(quantized);
        let q3_key = vol_sample.map_or(flat_key, |vol| {
            LightgridVariantKey::directional_with_gradient(
                vol.ambient,
                vol.directed,
                vol.dir_bevy,
                vol.gradient_bevy,
                LIGHTGRID_DEFAULT_HULL_RADIUS,
            )
        });
        let cluster = bsp.point_cluster(spawn.origin);
        let root = spawn_md3_lod_model_inner(
            &mut commands,
            &mut ctx,
            &mut cache,
            &spawn.model,
            spawn.skin.as_deref(),
            transform,
            spawn.scale,
            Some(flat_key),
            Some(q3_key),
            use_directional,
            Some(quantized),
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
/// `PostUpdate`, after transform propagation and before visibility propagation (#214): uses
/// this frame's camera pose. Models hidden last frame (PVS-culled or under a hidden parent) are
/// skipped; models entirely behind the camera take their coarsest LOD
/// ([`compute_lod_at_depth`], #213). Skips the scan entirely when the camera pose, projection,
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
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;

    use super::*;

    fn ent(pairs: &[(&str, &str)]) -> BspEntity {
        BspEntity {
            properties: pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect::<HashMap<_, _>>(),
        }
    }

    #[test]
    fn parses_static_misc_gamemodels_like_sp_misc_gamemodel() {
        let e = ent(&[
            ("classname", "misc_gamemodel"),
            ("model", "models/mapobjects/light/bel_lamp_2k_gm.md3"),
            ("modelscale", ".5"),
            ("origin", "150 2207 442"),
            ("angle", "90"),
        ]);
        let s = misc_gamemodel_from_entity(&e).unwrap();
        assert_eq!(s.origin, glam::Vec3::new(150.0, 2207.0, 442.0));
        assert_eq!(s.angles, glam::Vec3::new(0.0, 90.0, 0.0));
        assert_eq!(s.scale, glam::Vec3::splat(0.5));

        let v = ent(&[
            ("classname", "misc_gamemodel"),
            ("model", "a.md3"),
            ("modelscale_vec", "1 2 3"),
            ("angles", "10 20 30"),
        ]);
        let s = misc_gamemodel_from_entity(&v).unwrap();
        assert_eq!(s.scale, glam::Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(s.angles, glam::Vec3::new(10.0, 20.0, 30.0));

        for key in ["targetname", "scriptname", "spawnflags"] {
            let server = ent(&[
                ("classname", "misc_gamemodel"),
                ("model", "a.md3"),
                (key, "x"),
            ]);
            assert!(misc_gamemodel_from_entity(&server).is_none(), "{key}");
        }
        assert!(misc_gamemodel_from_entity(&ent(&[("classname", "func_static")])).is_none());
    }

    #[derive(Resource)]
    struct CameraPose(Vec3);

    /// Stand-in for `sync_live_camera_system`: moves the camera in `PostUpdate` before
    /// transform propagation.
    fn move_camera(pose: Res<CameraPose>, mut cameras: Query<&mut Transform, With<Camera3d>>) {
        for mut transform in &mut cameras {
            transform.translation = pose.0;
        }
    }

    #[test]
    fn model_lods_use_this_frames_camera_and_drop_behind_it() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::transform::TransformPlugin))
            .init_resource::<ModelLodSettings>()
            .insert_resource(CameraPose(Vec3::ZERO))
            .add_systems(
                PostUpdate,
                (
                    move_camera.before(TransformSystems::Propagate),
                    update_model_lods_system.after(TransformSystems::Propagate),
                ),
            );
        // Camera at the origin looking down -Z; a radius-10 model 100 units ahead.
        app.world_mut().spawn(Camera3d::default());
        let root = app
            .world_mut()
            .spawn((
                Transform::from_xyz(0.0, 0.0, -100.0),
                Visibility::Inherited,
                InheritedVisibility::VISIBLE,
            ))
            .id();
        let levels: Vec<Entity> = (0..3)
            .map(|lod| {
                let vis = if lod == 0 {
                    Visibility::Inherited
                } else {
                    Visibility::Hidden
                };
                app.world_mut()
                    .spawn((Transform::IDENTITY, vis, ChildOf(root)))
                    .id()
            })
            .collect();
        app.world_mut().entity_mut(root).insert(ModelLods {
            levels: levels.clone(),
            radius: 10.0,
            active: 0,
        });
        app.update();
        assert_eq!(app.world().get::<ModelLods>(root).unwrap().active, 0);

        // The camera moves past the model in `PostUpdate`: the same frame already sees it
        // entirely behind the view and switches to the coarsest LOD.
        app.world_mut().resource_mut::<CameraPose>().0 = Vec3::new(0.0, 0.0, -200.0);
        app.update();
        assert_eq!(app.world().get::<ModelLods>(root).unwrap().active, 2);
        assert_eq!(
            *app.world().get::<Visibility>(levels[2]).unwrap(),
            Visibility::Inherited
        );
        assert_eq!(
            *app.world().get::<Visibility>(levels[0]).unwrap(),
            Visibility::Hidden
        );

        // Hidden (e.g. PVS-culled) models are not re-evaluated.
        app.world_mut().entity_mut(root).insert(Visibility::Hidden);
        app.world_mut().resource_mut::<CameraPose>().0 = Vec3::ZERO;
        app.update();
        assert_eq!(app.world().get::<ModelLods>(root).unwrap().active, 2);
    }

    #[test]
    fn lod_cvars_sync_into_model_lod_settings() {
        let mut app = App::new();
        app.init_resource::<RenderCvarState>()
            .init_resource::<ModelLodSettings>()
            .add_systems(Update, sync_model_lod_settings_system);
        app.update();
        assert_eq!(
            *app.world().resource::<ModelLodSettings>(),
            ModelLodSettings::default()
        );
        {
            let mut cvars = app.world_mut().resource_mut::<RenderCvarState>();
            cvars.lod_bias = 1;
            cvars.lod_scale = 2.5;
        }
        app.update();
        let lod = *app.world().resource::<ModelLodSettings>();
        assert_eq!(lod.lod_bias, 1);
        assert!((lod.lod_scale - 2.5).abs() < 1e-6);
    }

    #[test]
    fn model_transform_maps_et_axes_and_scale() {
        let t = et_model_transform(
            glam::Vec3::new(1.0, 2.0, 3.0),
            glam::Vec3::new(0.0, 90.0, 0.0),
            glam::Vec3::new(1.0, 2.0, 3.0),
        );
        assert!((t.translation - Vec3::new(1.0, 3.0, -2.0)).length() < 1e-5);
        // yaw 90: model forward (+X local) faces ET +Y = Bevy -Z.
        assert!((t.rotation * Vec3::X - Vec3::NEG_Z).length() < 1e-4);
        assert_eq!(t.scale, Vec3::new(1.0, 3.0, 2.0));
    }

    fn local_et_dir() -> Option<PathBuf> {
        std::env::var_os("ETGOLD_ET_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("etlegacy")))
    }

    #[test]
    fn offline_scripted_preview_extracts_server_props_without_duplicating_static() {
        let static_gm = ent(&[
            ("classname", "misc_gamemodel"),
            ("model", "models/mapobjects/light/bel_lamp_2k_gm.md3"),
            ("origin", "10 20 30"),
        ]);
        assert!(misc_gamemodel_from_entity(&static_gm).is_some());
        assert!(offline_scripted_preview_from_entity(&static_gm).is_none());

        let radar_dish = ent(&[
            ("classname", "misc_gamemodel"),
            ("model", "models/mapobjects/radar/radar_dish.md3"),
            ("scriptname", "radar_dish_west"),
            ("origin", "-100 200 300"),
            ("angle", "180"),
        ]);
        assert!(misc_gamemodel_from_entity(&radar_dish).is_none());
        let dish = offline_scripted_preview_from_entity(&radar_dish).expect("radar dish");
        assert_eq!(dish.model, "models/mapobjects/radar/radar_dish.md3");
        assert_eq!(dish.origin, glam::Vec3::new(-100.0, 200.0, 300.0));
        assert_eq!(dish.angles, glam::Vec3::new(0.0, 180.0, 0.0));

        let truck = ent(&[
            ("classname", "script_mover"),
            ("model", "*14"),
            ("model2", "models/mapobjects/blitz_sd/blitzbody.md3"),
            ("origin", "500 -400 -300"),
            ("angles", "0 90 0"),
        ]);
        let truck_spawn = offline_scripted_preview_from_entity(&truck).expect("truck");
        assert_eq!(
            truck_spawn.model,
            "models/mapobjects/blitz_sd/blitzbody.md3"
        );

        let hidden_mover = ent(&[
            ("classname", "script_mover"),
            ("model2", "models/mapobjects/blitz_sd/blitzbody.md3"),
            ("spawnflags", "1"),
        ]);
        assert!(offline_scripted_preview_from_entity(&hidden_mover).is_none());

        let flag = ent(&[
            ("classname", "props_decoration"),
            ("model2", "models/mapobjects/flag/flag_axis.md3"),
            ("origin", "1 2 3"),
        ]);
        let flag_spawn = offline_scripted_preview_from_entity(&flag).expect("flag");
        assert_eq!(flag_spawn.model, "models/mapobjects/flag/flag_axis.md3");

        let mg42 = ent(&[("classname", "misc_mg42"), ("origin", "5 6 7")]);
        let mg42_spawn = offline_scripted_preview_from_entity(&mg42).expect("mg42");
        assert_eq!(mg42_spawn.model, DEFAULT_MG42_MODEL);
    }

    #[test]
    fn live_session_despawns_offline_scripted_previews() {
        let mut app = App::new();
        app.init_resource::<LoadedMapAssets>()
            .init_resource::<RenderSettings>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Q3EnhancedMaterial>>()
            .init_resource::<Q3MaterialAnimations>()
            .init_resource::<Assets<Image>>()
            .init_resource::<TextureCache>()
            .init_resource::<ModelMaterialCache>()
            .init_resource::<crate::bridge::net_loop::LiveFrame>()
            .init_resource::<OfflineScriptedPreviewConfig>()
            .add_systems(Update, spawn_misc_gamemodels_system);

        let preview = app.world_mut().spawn(OfflineScriptedPreview).id();
        app.update();
        assert!(app.world().get_entity(preview).is_ok());

        app.world_mut()
            .resource_mut::<crate::bridge::net_loop::LiveFrame>()
            .active = true;
        app.update();
        assert!(app.world().get_entity(preview).is_err());
    }

    #[test]
    fn stock_goldrush_misc_gamemodels_resolve_when_present() {
        let Some(root) = local_et_dir() else {
            return;
        };
        if !root.join("etmain/pak0.pk3").is_file() {
            return;
        }
        let Ok(vfs) = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(root, "", "etmain")) else {
            return;
        };
        let bsp = BspMap::load_from_vfs(&vfs, "goldrush").expect("goldrush.bsp");
        let spawns = extract_misc_gamemodels(&bsp);
        assert_eq!(spawns.len(), 217);
        let mut paths: Vec<&str> = spawns.iter().map(|s| s.model.as_str()).collect();
        paths.sort_unstable();
        paths.dedup();
        for path in paths {
            let set =
                Md3LodSet::load_from_vfs(&vfs, path).unwrap_or_else(|e| panic!("{path}: {e}"));
            assert!(!set.lods[0].surfaces.is_empty(), "{path}");
        }
    }
}

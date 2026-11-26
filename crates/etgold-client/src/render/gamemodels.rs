//! Client-side static `misc_gamemodel` entities (`SP_misc_gamemodel` / `CG_DrawMiscGamemodels`)
//! and `.md3` / `.mdc` LOD switching (`R_ComputeLOD`, `r_lodbias`, `r_lodscale`) (#81).

use std::collections::HashMap;
use std::sync::Arc;

use bevy::camera::visibility::RenderLayers;
use bevy::prelude::*;
use etgold_bsp::{BspEntity, BspMap};
use etgold_models::lod::DEFAULT_LOD_SCALE;
use etgold_models::{Md3LodSet, angles_to_axis, compute_lod_at_depth};
use tracing::debug;

use super::bsp_loader::{
    LoadedMapAssets, MapVfsResource, PvsCluster, TextureCache, all_scene_layers,
};
use super::coords::et_to_bevy_pos;
use super::image_quality::RenderCvarState;
use super::lighting::{
    LightgridLit, LightgridTemplate, MapEntity, sample_lightgrid_et_combined,
};
use super::material::{
    LightgridVariantKey, ModelMaterialCache, Q3EnhancedMaterial, Q3MaterialAnimations,
};
use super::models::{
    ModelMaterial, Q3ModelAssetCtx, et_axis_to_bevy_rotation, et_scale_to_bevy, md3_parts_q3,
    missing_model_placeholder, tag_model_deform_entity,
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
    let scale = ent
        .get_vec3("modelscale_vec")
        .or_else(|| ent.get_f32("modelscale").map(glam::Vec3::splat))
        .unwrap_or(glam::Vec3::ONE);
    Some(MiscGameModelSpawn {
        model,
        skin,
        origin: ent.origin().unwrap_or(glam::Vec3::ZERO),
        angles: ent.angles().unwrap_or(glam::Vec3::ZERO),
        scale,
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

fn build_lod_parts_with_skin(
    set: Arc<Md3LodSet>,
    skin: Option<&etgold_models::SkinMapping>,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Option<LodParts> {
    let parts: Vec<_> = set
        .lods
        .iter()
        .map(|m| md3_parts_q3(m, 0, skin, ctx))
        .collect();
    parts
        .first()
        .is_some_and(|p| !p.is_empty())
        .then(|| Arc::new((parts, set)))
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
        .map_err(|err| debug!(path, %err, "failed to load model"))
        .ok()?;
    let skin = skin_path
        .and_then(|sp| vfs.read_string(sp).ok())
        .and_then(|txt| etgold_models::SkinMapping::parse(&txt).ok());
    build_lod_parts_with_skin(Arc::new(set), skin.as_ref(), ctx)
}

/// Spawn a (possibly multi-LOD) `.md3`/`.mdc` model root at `transform`; missing models get a
/// magenta debug placeholder. `scale` is the ET-space model scale used for the LOD radius.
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
        commands,
        ctx,
        cache,
        path,
        skin_path,
        transform,
        scale,
        key,
        key,
        false,
        None,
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
            let (mesh, material) = missing_model_placeholder(ctx);
            commands.spawn((
                Mesh3d(mesh),
                MeshMaterial3d(material),
                Transform::IDENTITY,
                RenderLayers::layer(0),
                ChildOf(root),
            ));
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

/// Spawns client-side `misc_gamemodel`s when a new BSP is loaded (tagged [`MapEntity`] so the
/// map loader despawns them on the next map change).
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
    mut last_bsp: Local<Option<usize>>,
) {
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
    if spawns.is_empty() {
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
    for spawn in &spawns {
        let transform = et_model_transform(spawn.origin, spawn.angles, spawn.scale);
        let (tint, dir_sample) = sample_lightgrid_et_combined(bsp, spawn.origin);
        let quantized = super::lighting::quantize_lightgrid_color(tint);
        let flat_key = LightgridVariantKey::Flat(quantized);
        let q3_key = dir_sample.map_or(flat_key, |(amb, dir_col, dir_bevy)| {
            LightgridVariantKey::directional(amb, dir_col, dir_bevy)
        });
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
        let cluster = bsp.point_cluster(spawn.origin);
        commands.entity(root).insert((
            MapEntity,
            PvsCluster::single(cluster),
            all_scene_layers(),
            MiscGameModel {
                model: spawn.model.clone(),
            },
        ));
    }
    debug!(count = spawns.len(), "spawned client-side misc_gamemodels");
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

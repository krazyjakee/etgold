//! Client-side static `misc_gamemodel` entities (`SP_misc_gamemodel` / `CG_DrawMiscGamemodels`)
//! and `.md3` / `.mdc` LOD switching (`R_ComputeLOD`, `r_lodbias`, `r_lodscale`) (#81).

use std::collections::HashMap;
use std::sync::Arc;

use bevy::prelude::*;
use etgold_bsp::{BspEntity, BspMap};
use etgold_models::lod::DEFAULT_LOD_SCALE;
use etgold_models::{Md3LodSet, angles_to_axis, compute_lod, project_radius};
use tracing::debug;

use super::bsp_loader::{LoadedMapAssets, MapVfsResource, PvsCluster, TextureCache};
use super::coords::et_to_bevy_pos;
use super::lighting::{MapEntity, lightgrid_et_tint, quantize_lightgrid_color};
use super::material::{Q3EnhancedMaterial, Q3MaterialAnimations};
use super::models::{
    ModelMaterial, Q3ModelAssetCtx, et_axis_to_bevy_rotation, et_scale_to_bevy, md3_parts_q3,
    missing_model_placeholder,
};
use super::presets::RenderSettings;
use super::sky::SkyPortalCamera;

/// A static `misc_gamemodel` parsed from the BSP entity lump.
#[derive(Debug, Clone, PartialEq)]
pub struct MiscGameModelSpawn {
    /// Model path (`.md3`, `.mdc` fallback by magic).
    pub model: String,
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
    let scale = ent
        .get_vec3("modelscale_vec")
        .or_else(|| ent.get_f32("modelscale").map(glam::Vec3::splat))
        .unwrap_or(glam::Vec3::ONE);
    Some(MiscGameModelSpawn {
        model,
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

fn load_lod_parts(path: &str, ctx: &mut Q3ModelAssetCtx<'_>) -> Option<LodParts> {
    let vfs = ctx.vfs?;
    let set = Md3LodSet::load_from_vfs(vfs, path)
        .map_err(|err| debug!(path, %err, "failed to load model"))
        .ok()?;
    let parts: Vec<_> = set
        .lods
        .iter()
        .map(|m| md3_parts_q3(m, 0, None, ctx))
        .collect();
    parts
        .first()
        .is_some_and(|p| !p.is_empty())
        .then(|| Arc::new((parts, Arc::new(set))))
}

/// Spawn a (possibly multi-LOD) `.md3`/`.mdc` model root at `transform`; missing models get a
/// magenta debug placeholder. `scale` is the ET-space model scale used for the LOD radius.
/// When `lightgrid_tint` is provided, each lit surface material is tinted once at spawn time
/// (cached by `(path, quantized_rgb)` in `tinted_cache`) so static props reflect indoor/outdoor
/// BSP lightgrid shading without per-frame overhead.
#[allow(clippy::too_many_arguments)]
pub fn spawn_md3_lod_model(
    commands: &mut Commands,
    ctx: &mut Q3ModelAssetCtx<'_>,
    cache: &mut HashMap<String, Option<LodParts>>,
    tinted_cache: &mut HashMap<(String, [u8; 3]), LodParts>,
    path: &str,
    transform: Transform,
    scale: glam::Vec3,
    lightgrid_tint: Option<Color>,
) -> Entity {
    let lower = path.to_ascii_lowercase();
    let base_parts = cache
        .entry(lower.clone())
        .or_insert_with(|| load_lod_parts(path, ctx))
        .clone();
    let parts = match (base_parts, lightgrid_tint) {
        (Some(base), Some(tint)) => {
            let key = (lower, quantize_lightgrid_color(tint));
            let tinted = tinted_cache
                .entry(key)
                .or_insert_with(|| {
                    let (lod_parts, set) = &*base;
                    let tinted_lods = lod_parts
                        .iter()
                        .map(|meshes| {
                            meshes
                                .iter()
                                .map(|(mesh, mat)| {
                                    if mat.receives_lightgrid(ctx.materials, ctx.q3_materials) {
                                        let orig_color =
                                            mat.base_color(ctx.materials, ctx.q3_materials);
                                        let cloned = mat.clone_for_instance(
                                            ctx.materials,
                                            ctx.q3_materials,
                                            ctx.material_animations,
                                        );
                                        cloned.apply_lightgrid_tint(
                                            orig_color,
                                            tint,
                                            ctx.materials,
                                            ctx.q3_materials,
                                        );
                                        (mesh.clone(), cloned)
                                    } else {
                                        (mesh.clone(), mat.clone())
                                    }
                                })
                                .collect()
                        })
                        .collect();
                    Arc::new((tinted_lods, Arc::clone(set)))
                })
                .clone();
            Some(tinted)
        }
        (parts, _) => parts,
    };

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
            let mut levels = Vec::with_capacity(lod_parts.len());
            for (lod, meshes) in lod_parts.iter().enumerate() {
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
                for (mesh, material) in meshes {
                    material.spawn_child(
                        commands,
                        mesh.clone(),
                        Transform::IDENTITY,
                        level,
                        false,
                        None,
                    );
                }
                levels.push(level);
            }
            commands.entity(root).insert(ModelLods {
                levels,
                radius: set.radius(0, scale),
                active: 0,
            });
        }
        None => {
            let (mesh, material) = missing_model_placeholder(ctx.meshes, ctx.materials);
            commands.spawn((
                Mesh3d(mesh),
                MeshMaterial3d(material),
                Transform::IDENTITY,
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
    };
    let mut cache = HashMap::new();
    let mut tinted_cache = HashMap::new();
    for spawn in &spawns {
        let transform = et_model_transform(spawn.origin, spawn.angles, spawn.scale);
        let lightgrid_tint = Some(lightgrid_et_tint(bsp, spawn.origin));
        let root = spawn_md3_lod_model(
            &mut commands,
            &mut ctx,
            &mut cache,
            &mut tinted_cache,
            &spawn.model,
            transform,
            spawn.scale,
            lightgrid_tint,
        );
        let cluster = bsp.point_cluster(spawn.origin);
        commands.entity(root).insert((
            MapEntity,
            PvsCluster::single(cluster),
            MiscGameModel {
                model: spawn.model.clone(),
            },
        ));
    }
    debug!(count = spawns.len(), "spawned client-side misc_gamemodels");
}

/// Picks the visible LOD of every [`ModelLods`] from the main camera (`R_ComputeLOD`).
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
    mut models: Query<(&GlobalTransform, &mut ModelLods)>,
    mut visibility: Query<&mut Visibility>,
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
    for (transform, mut lods) in &mut models {
        if lods.levels.len() < 2 {
            continue;
        }
        let depth = forward.dot(transform.translation() - cam_pos);
        let lod = compute_lod(
            project_radius(lods.radius, depth, proj_y),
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

    #[test]
    fn stock_goldrush_misc_gamemodels_resolve_when_present() {
        let root = std::path::Path::new("/home/krazy/etlegacy");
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

use std::collections::HashMap;
use std::path::PathBuf;

use bevy::prelude::*;
use etgold_bsp::{BspEntity, BspMap};
use etgold_models::Md3LodSet;

use super::*;
use crate::render::TextureCache;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::image_quality::RenderCvarState;
use crate::render::material::{ModelMaterialCache, Q3EnhancedMaterial, Q3MaterialAnimations};
use crate::render::presets::RenderSettings;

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
    assert_eq!(mg42_spawn.origin.z, 7.);
    let coach = ent(&[
        ("classname", "misc_mg42"),
        ("model", "models/multiplayer/mg42/mg42.md3"),
        ("origin", "0 0 1836"),
    ]);
    let preview = offline_scripted_preview_from_entity(&coach).unwrap();
    assert_eq!(preview.origin.z, 1860.);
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
fn offline_preview_beams_resolve_railgun_crane_cables() {
    let entities = vec![
        ent(&[
            ("classname", "script_mover"),
            ("targetname", "crane"),
            ("origin", "1216 1256 652"),
        ]),
        ent(&[
            ("classname", "script_mover"),
            ("scriptname", "crane_hook"),
            ("targetname", "crane_hook"),
            ("origin", "1216 1256 411"),
        ]),
        ent(&[
            ("classname", "misc_beam"),
            ("shader", "textures/mp_railgun/cable"),
            ("message", "crane"),
            ("target", "crane_hook"),
            ("origin", "1216 1256 652"),
        ]),
        ent(&[
            ("classname", "misc_beam"),
            ("shader", "textures/mp_railgun/cable"),
            ("target", "crane_hook"),
            ("origin", "1000 1256 652"),
        ]),
    ];

    let beams = extract_offline_preview_beams_from_entities(&entities, None);
    assert_eq!(beams.len(), 2);
    assert_eq!(beams[0].start, glam::Vec3::new(1216.0, 1256.0, 652.0));
    assert_eq!(beams[0].end, glam::Vec3::new(1216.0, 1256.0, 411.0));
    assert_eq!(beams[0].shader, "textures/mp_railgun/cable");
    // Without `message`, falls back to the beam entity's own origin.
    assert_eq!(beams[1].start, glam::Vec3::new(1000.0, 1256.0, 652.0));
    assert_eq!(beams[1].end, glam::Vec3::new(1216.0, 1256.0, 411.0));

    // If the target endpoint is hidden by map script at spawn, the beam is skipped.
    let hidden_state = crate::render::map_script::evaluate_entities_initial_state(
        &entities,
        Some("crane_hook { spawn { setstate crane_hook invisible } }"),
        None,
    );
    assert!(extract_offline_preview_beams_from_entities(&entities, Some(&hidden_state)).is_empty());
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
        let set = Md3LodSet::load_from_vfs(&vfs, path).unwrap_or_else(|e| panic!("{path}: {e}"));
        assert!(!set.lods[0].surfaces.is_empty(), "{path}");
    }
}

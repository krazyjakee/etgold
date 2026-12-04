use std::collections::HashSet;
use std::sync::Arc;

use bevy::asset::AssetId;
use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use etgold_cgame::CGameShaderRemap;
use etgold_shader::ShaderLibrary;

use super::super::bsp_loader::{
    LoadedMapAssets, MapVfsResource, MergedSunShadowSource, SunShadowCasterBatch,
    SunShadowCasterMeta, TextureCache,
};
use super::super::material::{
    LightgridVariantKey, ModelMaterialCache, Q3EnhancedMaterial, Q3MaterialAnimations,
    plain_q3_material,
};
use super::super::presets::RenderSettings;
use super::script_scan::PrewarmedRemapWarmupEntry;
use super::table::RemapTargetKey;
use super::*;

#[test]
fn remap_table_applies_resolves_and_reverts() {
    let mut table = ShaderRemapTable::default();
    assert!(table.apply("textures/radar/door_off.tga", "textures/radar/door_on", 1.5));
    assert_eq!(table.len(), 1);
    assert_eq!(
        table.resolve("Textures/Radar/Door_Off"),
        "textures/radar/door_on"
    );
    assert_eq!(
        table.get("textures/radar/door_off").map(|e| e.time_offset),
        Some(1.5)
    );
    // Unrelated shaders resolve to themselves.
    assert_eq!(table.resolve("textures/x/y"), "textures/x/y");
    // Re-applying the same remap is not a change.
    assert!(!table.apply("textures/radar/door_off", "textures/radar/door_on", 1.5));
    // Retargeting is a change; single hop only.
    assert!(table.apply("textures/radar/door_on", "textures/radar/door_broken", 0.0));
    assert_eq!(
        table.resolve("textures/radar/door_off"),
        "textures/radar/door_on"
    );
    // Remapping to itself or to an empty name reverts.
    assert!(table.apply("textures/radar/door_off", "textures/radar/door_off", 0.0));
    assert!(table.apply("textures/radar/door_on", "", 0.0));
    assert!(table.is_empty());
    assert!(!table.apply("textures/radar/door_on", "", 0.0));
    assert!(!table.apply("", "textures/a", 0.0));
}

#[derive(Resource, Default)]
struct RemapChurn {
    state_changed: bool,
    untouched_changed: bool,
    remapped_changed: bool,
}

#[derive(Resource)]
struct Surfaces {
    untouched: Entity,
    remapped: Entity,
}

fn record_remap_churn(
    state: Res<ShaderRemapState>,
    surfaces: Res<Surfaces>,
    materials: Query<Ref<MeshMaterial3d<Q3EnhancedMaterial>>>,
    mut churn: ResMut<RemapChurn>,
) {
    churn.state_changed = state.is_changed();
    churn.untouched_changed = materials.get(surfaces.untouched).unwrap().is_changed();
    churn.remapped_changed = materials.get(surfaces.remapped).unwrap().is_changed();
}

#[test]
fn active_remaps_do_not_dirty_state_or_untouched_surfaces_each_frame() {
    // A full pass only flags the surfaces it swaps; steady frames flag nothing.
    let mut app = App::new();
    app.add_message::<ShaderRemapEvent>()
        .init_resource::<ShaderRemapState>()
        .init_resource::<RenderSettings>()
        .init_resource::<Assets<Image>>()
        .init_resource::<Assets<Q3EnhancedMaterial>>()
        .init_resource::<Q3MaterialAnimations>()
        .init_resource::<TextureCache>()
        .init_resource::<RemapChurn>()
        .add_systems(
            Update,
            (apply_shader_remaps_system, record_remap_churn).chain(),
        );
    let id = |n: u128| {
        Handle::<Q3EnhancedMaterial>::Uuid(
            bevy::asset::uuid::Uuid::from_u128(n),
            std::marker::PhantomData,
        )
    };
    let (door_off, door_on, wall) = (id(1), id(2), id(3));
    {
        let mut state = app.world_mut().resource_mut::<ShaderRemapState>();
        state.register_material(&door_off, "textures/radar/door_off", true);
        state.register_material(&wall, "textures/radar/wall", true);
        // Pre-built target so the test needs no VFS.
        state.remap_materials.insert(
            RemapTargetKey {
                shader: "textures/radar/door_on".to_owned(),
                has_lightmap: true,
                is_model: false,
                time_offset: 0,
            },
            door_on.clone(),
        );
    }
    let remapped = app.world_mut().spawn(MeshMaterial3d(door_off.clone())).id();
    let untouched = app.world_mut().spawn(MeshMaterial3d(wall.clone())).id();
    app.insert_resource(Surfaces {
        untouched,
        remapped,
    });
    app.update();
    app.update();

    app.world_mut().write_message(ShaderRemapEvent::new(
        "textures/radar/door_off",
        "textures/radar/door_on",
    ));
    app.update();
    let churn = app.world().resource::<RemapChurn>();
    assert!(churn.state_changed && churn.remapped_changed);
    assert!(
        !churn.untouched_changed,
        "full pass must not flag untouched surfaces"
    );
    assert_eq!(
        app.world()
            .get::<MeshMaterial3d<Q3EnhancedMaterial>>(remapped)
            .unwrap()
            .0,
        door_on
    );

    // Remap still active: steady frames touch nothing.
    for _ in 0..3 {
        app.update();
        let churn = app.world().resource::<RemapChurn>();
        assert!(!churn.state_changed && !churn.remapped_changed && !churn.untouched_changed);
    }

    // Reverting restores the original material.
    app.world_mut()
        .write_message(ShaderRemapEvent::new("textures/radar/door_off", ""));
    app.update();
    assert_eq!(
        app.world()
            .get::<MeshMaterial3d<Q3EnhancedMaterial>>(remapped)
            .unwrap()
            .0,
        door_off
    );
    assert!(app.world().get::<RemappedSurface>(remapped).is_none());
}

#[test]
fn remap_state_tracks_dirty_and_converts_cgame_remaps() {
    let mut state = ShaderRemapState::default();
    let remap = CGameShaderRemap {
        old_shader: "textures/a".into(),
        new_shader: "textures/b".into(),
        time_offset: 2.0,
    };
    state.apply_event(&ShaderRemapEvent::from(&remap));
    assert!(state.dirty);
    assert_eq!(state.table.resolve("textures/a"), "textures/b");
    state.dirty = false;
    state.clear();
    assert!(state.dirty && state.table.is_empty());
}

fn remap_test_app() -> App {
    let mut app = App::new();
    app.add_message::<ShaderRemapEvent>()
        .init_resource::<ShaderRemapState>()
        .init_resource::<RenderSettings>()
        .init_resource::<Assets<Image>>()
        .init_resource::<Assets<Q3EnhancedMaterial>>()
        .init_resource::<Q3MaterialAnimations>()
        .init_resource::<TextureCache>()
        .init_resource::<ModelMaterialCache>()
        .init_resource::<Time>()
        .add_systems(Update, apply_shader_remaps_system);
    app
}

fn material_of(app: &App, e: Entity) -> AssetId<Q3EnhancedMaterial> {
    app.world()
        .get::<MeshMaterial3d<Q3EnhancedMaterial>>(e)
        .unwrap()
        .0
        .id()
}

#[test]
fn model_surfaces_follow_remaps_across_lightgrid_variant_swaps() {
    let mut app = remap_test_app();
    let settings = RenderSettings::default();
    let world = app.world_mut();
    let template = world
        .resource_mut::<Assets<Q3EnhancedMaterial>>()
        .add(plain_q3_material(StandardMaterial::default(), &settings));
    let (dark, lit) = (
        LightgridVariantKey::Flat([4, 4, 4]),
        LightgridVariantKey::Flat([28, 28, 28]),
    );
    let (dark_variant, lit_variant) =
        world.resource_scope(|world, mut cache: Mut<ModelMaterialCache>| {
            cache.insert_q3_template("models/test/flag", template.clone());
            world.resource_scope(|world, mut anims: Mut<Q3MaterialAnimations>| {
                let mut mats = world.resource_mut::<Assets<Q3EnhancedMaterial>>();
                (
                    cache.q3_variant(&template, dark, &mut mats, &mut anims),
                    cache.q3_variant(&template, lit, &mut mats, &mut anims),
                )
            })
        });
    assert_ne!(dark_variant, lit_variant);
    // Pre-built target template so the test needs no VFS: lightgrid variants are cached
    // solely in `ModelMaterialCache` so `prune_unused_variants` can evict unused buckets.
    let target_template = world
        .resource_mut::<Assets<Q3EnhancedMaterial>>()
        .add(plain_q3_material(StandardMaterial::default(), &settings));
    let target_template_id = target_template.id();
    {
        let mut state = world.resource_mut::<ShaderRemapState>();
        state.remap_materials.insert(
            RemapTargetKey {
                shader: "models/test/flag_axis".into(),
                has_lightmap: false,
                is_model: true,
                time_offset: 0,
            },
            target_template,
        );
    }
    let flag = world.spawn(MeshMaterial3d(dark_variant.clone())).id();
    app.update();
    app.world_mut().write_message(ShaderRemapEvent::new(
        "models/test/flag",
        "models/test/flag_axis",
    ));
    app.update();
    let dark_target_id = material_of(&app, flag);
    assert_ne!(dark_target_id, dark_variant.id());
    assert_ne!(dark_target_id, target_template_id);

    // The lightgrid system swaps in another variant of the original template: the remap
    // follows with the matching target variant derived from the same cached template.
    app.world_mut()
        .get_mut::<MeshMaterial3d<Q3EnhancedMaterial>>(flag)
        .unwrap()
        .0 = lit_variant.clone();
    app.update();
    let lit_target_id = material_of(&app, flag);
    assert_ne!(lit_target_id, lit_variant.id());
    assert_ne!(lit_target_id, dark_target_id);
    assert_eq!(
        app.world()
            .get::<RemappedSurface>(flag)
            .map(|r| r.original.id()),
        Some(lit_variant.id())
    );
    // `ShaderRemapState` keeps only the template, never strong handles to lightgrid variants:
    // once `flag` moved to `lit`, pruning evicts the unused `dark` target variant.
    let variants_before = app.world().resource::<ModelMaterialCache>().variant_count();
    app.world_mut()
        .resource_mut::<ModelMaterialCache>()
        .prune_unused_variants();
    let variants_after = app.world().resource::<ModelMaterialCache>().variant_count();
    assert!(variants_after < variants_before);

    // Reverting restores the current original variant and prunes the unused remap template.
    app.world_mut()
        .write_message(ShaderRemapEvent::new("models/test/flag", ""));
    app.update();
    assert_eq!(material_of(&app, flag), lit_variant.id());
    assert!(app.world().get::<RemappedSurface>(flag).is_none());
    assert!(
        app.world()
            .resource::<ShaderRemapState>()
            .remap_materials
            .is_empty()
    );
}

#[test]
fn remaps_to_nodraw_hide_and_time_offsets_restart_the_stage_clock() {
    use super::super::material::Q3EnhancedKey;
    use std::collections::BTreeSet;
    let root = std::env::temp_dir().join(format!("etgold_remap_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("etmain")).expect("etmain dir");
    let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain"))
        .expect("mount temp VFS");
    let mut shaders = ShaderLibrary::new();
    shaders.add_script(
        r#"
        textures/test/hidden
        {
            surfaceparm nodraw
            surfaceparm nonsolid
        }
        textures/test/door_on
        {
            {
                map textures/test/door_on.tga
                tcMod scroll 0 1
            }
        }
        "#,
    );
    let mut app = remap_test_app();
    app.insert_resource(MapVfsResource {
        vfs: Arc::new(vfs),
        shaders: Arc::new(shaders),
    });
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_secs(5));
    let id = |n: u128| {
        Handle::<Q3EnhancedMaterial>::Uuid(
            bevy::asset::uuid::Uuid::from_u128(n),
            std::marker::PhantomData,
        )
    };
    let (crate_mat, sibling_mat, door_mat) = (id(1), id(2), id(3));
    let mesh_handle = |n: u128| {
        Handle::<Mesh>::Uuid(
            bevy::asset::uuid::Uuid::from_u128(n),
            std::marker::PhantomData,
        )
    };
    let (crate_mesh, caster_mesh) = (mesh_handle(100), mesh_handle(101));
    {
        let mut state = app.world_mut().resource_mut::<ShaderRemapState>();
        state.register_material(&crate_mat, "textures/test/crate", true);
        state.register_material(&sibling_mat, "textures/test/wall", true);
        state.register_material(&door_mat, "textures/test/door_off", true);
    }
    let caster = app
        .world_mut()
        .spawn((
            SunShadowCasterBatch,
            SunShadowCasterMeta {
                shaders: BTreeSet::from([
                    "textures/test/crate".to_owned(),
                    "textures/test/wall".to_owned(),
                ]),
                mesh: caster_mesh.clone(),
            },
            Mesh3d(caster_mesh.clone()),
        ))
        .id();
    let crate_surface = app
        .world_mut()
        .spawn((
            Mesh3d(crate_mesh.clone()),
            MeshMaterial3d(crate_mat),
            MergedSunShadowSource { caster },
            NotShadowCaster,
        ))
        .id();
    let sibling_wall = app
        .world_mut()
        .spawn((
            MeshMaterial3d(sibling_mat),
            MergedSunShadowSource { caster },
            NotShadowCaster,
        ))
        .id();
    let door = app.world_mut().spawn(MeshMaterial3d(door_mat)).id();
    app.update();
    app.world_mut().write_message(ShaderRemapEvent::new(
        "textures/test/crate",
        "textures/test/hidden",
    ));
    app.world_mut().write_message(ShaderRemapEvent {
        old_shader: "textures/test/door_off".into(),
        new_shader: "textures/test/door_on".into(),
        time_offset: 1234.5,
    });
    app.update();
    // If another test initialized the process-global `AsyncComputeTaskPool`, `door_on` decodes
    // asynchronously on a background worker: poll until pending async remaps complete.
    for _ in 0..400 {
        if app
            .world()
            .resource::<ShaderRemapState>()
            .pending_async
            .is_empty()
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        app.update();
    }

    // `nodraw` hides the surface by stashing/removing `Mesh3d` (no `Q3_FLAG_NODRAW` material)
    // and suspends the affected `SunShadowCasterBatch` while its sibling casts directly.
    assert!(app.world().get::<Mesh3d>(crate_surface).is_none());
    assert!(app.world().get::<NotShadowCaster>(crate_surface).is_some());
    assert!(app.world().get::<Mesh3d>(caster).is_none());
    assert!(app.world().get::<NotShadowCaster>(sibling_wall).is_none());

    let mats = app.world().resource::<Assets<Q3EnhancedMaterial>>();
    let door_on = mats.get(material_of(&app, door)).expect("door target");
    // The target's clock starts when the remap is applied (`floatTime - timeOffset`).
    assert_eq!(door_on.extension.params.light_params.w, 5.0);
    assert_eq!(
        Q3EnhancedKey::from(&door_on.extension).bits & Q3EnhancedKey::NODRAW,
        0
    );

    // Reverting restores `Mesh3d`, resumes the merged caster, and re-applies `NotShadowCaster`.
    app.world_mut()
        .write_message(ShaderRemapEvent::new("textures/test/crate", ""));
    app.update();
    assert_eq!(
        app.world().get::<Mesh3d>(crate_surface).map(|m| m.0.id()),
        Some(crate_mesh.id())
    );
    assert_eq!(
        app.world().get::<Mesh3d>(caster).map(|m| m.0.id()),
        Some(caster_mesh.id())
    );
    assert!(app.world().get::<NotShadowCaster>(sibling_wall).is_some());
    let _ = std::fs::remove_dir_all(&root);
}

fn empty_bsp_map() -> etgold_bsp::BspMap {
    etgold_bsp::BspMap {
        header: etgold_bsp::BspHeader {
            magic: etgold_bsp::BSP_MAGIC,
            version: etgold_bsp::BSP_VERSION,
            lumps: [etgold_bsp::LumpDirEntry {
                offset: 0,
                length: 0,
            }; etgold_bsp::LUMP_COUNT],
        },
        entities: Vec::new(),
        shaders: Vec::new(),
        planes: Vec::new(),
        nodes: Vec::new(),
        leaves: Vec::new(),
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
        light_grid: etgold_bsp::LightGrid {
            origin: glam::Vec3::ZERO,
            cell_size: glam::Vec3::splat(64.0),
            bounds: [0, 0, 0],
            cells: Vec::new(),
        },
        vis_data: etgold_bsp::BspVisData::default(),
    }
}

#[test]
fn parse_script_remaps_handles_comments_quotes_case_whitespace_and_dedup() {
    let script = r#"
        game_manager
        {
            spawn
            {
                // remapshader textures/ignored/line_comment textures/ignored/target1
                /* remapshader textures/ignored/block_inline textures/ignored/target2 */
                /*
                   remapshader textures/ignored/block_multi textures/ignored/target3
                */
                remapshaderflush
                RemapShaderFlush textures/ignored/flush_from textures/ignored/flush_to
                remapshader
                remapshader only_one_arg
                remapshader "" textures/ignored/empty_from
                remapshader textures/ignored/empty_to ""
                remapshader textures/same/shader Textures/Same/Shader.TGA

                remapshader textures/oasis/wall_intact textures/oasis/wall_broken // trailing
                RemapShader "Textures\Oasis\Door_Off.tga" "textures/oasis/door_on.jpg"
                REMAPSHADER   textures/oasis/wall_intact   textures/oasis/wall_broken
                trigger open { remapshader "textures/oasis/alt_off" "textures/oasis/door_on" }
            }
        }
    "#;

    let pairs = parse_script_remap_pairs(script);
    assert_eq!(
        pairs,
        vec![
            ScriptShaderRemap {
                from: "textures/oasis/wall_intact".to_owned(),
                to: "textures/oasis/wall_broken".to_owned(),
            },
            ScriptShaderRemap {
                from: "textures/oasis/door_off".to_owned(),
                to: "textures/oasis/door_on".to_owned(),
            },
            ScriptShaderRemap {
                from: "textures/oasis/alt_off".to_owned(),
                to: "textures/oasis/door_on".to_owned(),
            },
        ]
    );

    let targets = parse_script_remap_targets(script);
    assert_eq!(
        targets,
        vec![
            "textures/oasis/wall_broken".to_owned(),
            "textures/oasis/door_on".to_owned(),
        ]
    );
}

#[test]
fn prestaged_remap_target_applies_without_vfs_decode_including_time_offset() {
    let root = std::env::temp_dir().join(format!("etgold_remap_prestage_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let maps_dir = root.join("etmain").join("maps");
    std::fs::create_dir_all(&maps_dir).expect("maps dir");
    std::fs::write(
        maps_dir.join("prestage_test.script"),
        r#"
        game_manager
        {
            spawn
            {
                remapshader textures/test/sign_off textures/test/sign_on
                remapshaderflush
            }
        }
        "#,
    )
    .expect("write script");

    let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain"))
        .expect("mount temp VFS");
    let mut shaders = ShaderLibrary::new();
    shaders.add_script(
        r#"
        textures/test/sign_on
        {
            {
                map textures/test/sign_on.tga
                tcMod scroll 0 1
            }
        }
        "#,
    );

    let mut app = remap_test_app();
    let bsp = Arc::new(empty_bsp_map());
    app.insert_resource(MapVfsResource {
        vfs: Arc::new(vfs),
        shaders: Arc::new(shaders),
    });
    app.insert_resource(LoadedMapAssets {
        map_name: Some("prestage_test".to_owned()),
        bsp: Some(bsp),
        ..default()
    });
    let settings = RenderSettings::default();
    let sign_off = app
        .world_mut()
        .resource_mut::<Assets<Q3EnhancedMaterial>>()
        .add(plain_q3_material(StandardMaterial::default(), &settings));
    app.world_mut()
        .resource_mut::<ShaderRemapState>()
        .register_material(&sign_off, "textures/test/sign_off", true);
    let surface = app.world_mut().spawn(MeshMaterial3d(sign_off.clone())).id();

    // Commit frame: pre-builds `.script` remap targets into `ShaderRemapState`.
    app.update();
    {
        let state = app.world().resource::<ShaderRemapState>();
        assert_eq!(state.prewarmed_warmup_entries().len(), 1);
        assert_eq!(
            state.prewarmed_warmup_entries()[0].source_shaders,
            vec!["textures/test/sign_off".to_owned()]
        );
        assert!(state.prewarmed_warmup_entries()[0].has_lightmap);
        assert!(state.pending_async.is_empty());
    }

    // Remove `MapVfsResource` so any synchronous VFS lookup or texture decode during mid-match
    // remaps is impossible.
    app.world_mut().remove_resource::<MapVfsResource>();

    // Zero time_offset remap hits the pre-staged template directly.
    app.world_mut().write_message(ShaderRemapEvent::new(
        "textures/test/sign_off",
        "textures/test/sign_on",
    ));
    app.update();
    let remapped_zero_id = material_of(&app, surface);
    assert_ne!(remapped_zero_id, sign_off.id());
    assert!(
        app.world()
            .resource::<ShaderRemapState>()
            .pending_async
            .is_empty()
    );

    // Reverting restores the original material while retaining the pre-staged base template.
    app.world_mut()
        .write_message(ShaderRemapEvent::new("textures/test/sign_off", ""));
    app.update();
    assert_eq!(material_of(&app, surface), sign_off.id());
    assert_eq!(
        app.world()
            .resource::<ShaderRemapState>()
            .remap_materials
            .len(),
        1
    );

    // Non-zero time_offset remap clones the pre-staged base template with a restarted clock,
    // still with `MapVfsResource` absent (zero VFS I/O).
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_secs(7));
    app.world_mut().write_message(ShaderRemapEvent {
        old_shader: "textures/test/sign_off".into(),
        new_shader: "textures/test/sign_on".into(),
        time_offset: 42.5,
    });
    app.update();
    let remapped_clock_id = material_of(&app, surface);
    assert_ne!(remapped_clock_id, sign_off.id());
    assert_ne!(remapped_clock_id, remapped_zero_id);
    let mat = app
        .world()
        .resource::<Assets<Q3EnhancedMaterial>>()
        .get(remapped_clock_id)
        .expect("cloned remap target material");
    assert_eq!(mat.extension.params.light_params.w, 7.0);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn unknown_remap_target_defers_via_async_job_keeping_original_until_ready() {
    let root = std::env::temp_dir().join(format!("etgold_remap_async_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("etmain")).expect("etmain dir");
    let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain"))
        .expect("mount temp VFS");
    let mut shaders = ShaderLibrary::new();
    shaders.add_script(
        r#"
        textures/test/mystery_on
        {
            {
                map textures/test/mystery_on.tga
                tcMod scroll 0 2
            }
        }
        "#,
    );

    let mut app = remap_test_app();
    app.insert_resource(MapVfsResource {
        vfs: Arc::new(vfs),
        shaders: Arc::new(shaders),
    });
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_secs(3));
    let settings = RenderSettings::default();
    let orig_mat = app
        .world_mut()
        .resource_mut::<Assets<Q3EnhancedMaterial>>()
        .add(plain_q3_material(StandardMaterial::default(), &settings));
    {
        let mut state = app.world_mut().resource_mut::<ShaderRemapState>();
        state.register_material(&orig_mat, "textures/test/mystery_off", true);
        // Local single-thread pool exercises real async spawning without initializing the
        // process-global `AsyncComputeTaskPool` `OnceLock`.
        state.test_task_pool = Some(bevy::tasks::TaskPoolBuilder::new().num_threads(1).build());
    }
    let surface = app.world_mut().spawn(MeshMaterial3d(orig_mat.clone())).id();
    app.update();

    app.world_mut().write_message(ShaderRemapEvent {
        old_shader: "textures/test/mystery_off".into(),
        new_shader: "textures/test/mystery_on".into(),
        time_offset: 99.0,
    });
    app.update();

    // Immediately after receiving an unknown target, the original material stays active while
    // the background texture-decode job runs.
    assert_eq!(material_of(&app, surface), orig_mat.id());
    assert!(app.world().get::<RemappedSurface>(surface).is_none());
    assert_eq!(
        app.world()
            .resource::<ShaderRemapState>()
            .pending_async
            .len(),
        1
    );

    // Poll until the background job finishes and swaps the surface.
    for _ in 0..400 {
        if app
            .world()
            .resource::<ShaderRemapState>()
            .pending_async
            .is_empty()
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        app.update();
    }
    assert!(
        app.world()
            .resource::<ShaderRemapState>()
            .pending_async
            .is_empty(),
        "async remap decode job should complete promptly"
    );
    let swapped_id = material_of(&app, surface);
    assert_ne!(swapped_id, orig_mat.id());
    assert_eq!(
        app.world()
            .get::<RemappedSurface>(surface)
            .map(|r| r.original.id()),
        Some(orig_mat.id())
    );
    let swapped = app
        .world()
        .resource::<Assets<Q3EnhancedMaterial>>()
        .get(swapped_id)
        .expect("async remap material");
    assert_eq!(swapped.extension.params.light_params.w, 3.0);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn pipeline_warmup_includes_prestaged_remap_target_signatures() {
    use bevy::asset::RenderAssetUsages;
    use bevy::mesh::{Indices, PrimitiveTopology};

    use super::super::bsp_loader::MapLoadState;
    use super::super::pipeline_warmup::{
        PipelineWarmupProxy, PipelineWarmupState, RenderPipelinesReady,
        spawn_map_pipeline_warmup_system,
    };

    let mut app = App::new();
    app.init_resource::<LoadedMapAssets>()
        .init_resource::<MapLoadState>()
        .init_resource::<RenderPipelinesReady>()
        .init_resource::<PipelineWarmupState>()
        .init_resource::<ShaderRemapState>()
        .init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<Image>>()
        .init_resource::<Assets<Q3EnhancedMaterial>>()
        .add_systems(Update, spawn_map_pipeline_warmup_system);

    let settings = RenderSettings::default();
    let opaque_mat = app
        .world_mut()
        .resource_mut::<Assets<Q3EnhancedMaterial>>()
        .add(plain_q3_material(StandardMaterial::default(), &settings));
    let additive_remap_mat = app
        .world_mut()
        .resource_mut::<Assets<Q3EnhancedMaterial>>()
        .add(plain_q3_material(
            StandardMaterial {
                alpha_mode: AlphaMode::Add,
                unlit: true,
                ..default()
            },
            &settings,
        ));
    let mesh = app.world_mut().resource_mut::<Assets<Mesh>>().add(
        Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0_f32; 3]; 3])
        .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0_f32, 1.0, 0.0]; 3])
        .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, vec![[0.0_f32; 2]; 3])
        .with_inserted_attribute(Mesh::ATTRIBUTE_UV_1, vec![[0.0_f32; 2]; 3])
        .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, vec![[1.0_f32; 4]; 3])
        .with_inserted_indices(Indices::U16(vec![0, 1, 2])),
    );

    app.world_mut()
        .spawn((Mesh3d(mesh), MeshMaterial3d(opaque_mat.clone())));
    {
        let mut remaps = app.world_mut().resource_mut::<ShaderRemapState>();
        remaps.register_material(&opaque_mat, "textures/test/wall", true);
        remaps.prewarmed_warmup.push(PrewarmedRemapWarmupEntry {
            source_shaders: vec!["textures/test/wall".to_owned()],
            material: additive_remap_mat.clone(),
            has_lightmap: true,
            casts_shadows: false,
        });
    }
    app.world_mut().resource_mut::<LoadedMapAssets>().bsp = Some(Arc::new(empty_bsp_map()));
    app.update();

    let mut proxy_q = app
        .world_mut()
        .query_filtered::<&MeshMaterial3d<Q3EnhancedMaterial>, With<PipelineWarmupProxy>>();
    let proxy_mats: HashSet<AssetId<Q3EnhancedMaterial>> =
        proxy_q.iter(app.world()).map(|m| m.0.id()).collect();
    assert!(proxy_mats.contains(&opaque_mat.id()));
    assert!(
        proxy_mats.contains(&additive_remap_mat.id()),
        "Phase-2 pipeline warmup must spawn a proxy for pre-staged remap targets"
    );
}

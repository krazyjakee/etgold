use super::super::material::plain_q3_material;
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
    // #218: a full pass only flags the surfaces it swaps; steady frames flag nothing.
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
    // solely in `ModelMaterialCache` so `prune_unused_variants` can evict unused buckets
    // (#359).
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
    // once `flag` moved to `lit`, pruning evicts the unused `dark` target variant (#359).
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

    // `nodraw` hides the surface by stashing/removing `Mesh3d` (no `Q3_FLAG_NODRAW` material)
    // and suspends the affected `SunShadowCasterBatch` while its sibling casts directly (#359).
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

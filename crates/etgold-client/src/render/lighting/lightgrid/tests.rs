use super::*;

fn multi_cell_bsp() -> BspMap {
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspHeader, BspVisData, LUMP_COUNT, LightGrid, LightGridCell,
        LumpDirEntry,
    };
    let cells = (0..4)
        .map(|i| LightGridCell {
            ambient: [30 + i * 50, 25 + i * 45, 20 + i * 40],
            directed: [20 + i * 55, 18 + i * 50, 15 + i * 45],
            lat_long: [i * 32, i * 24],
        })
        .collect();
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
        light_grid: LightGrid {
            origin: glam::Vec3::ZERO,
            cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
            bounds: [4, 1, 1],
            cells,
        },
        vis_data: BspVisData::default(),
    }
}

#[test]
fn moving_q3_models_share_one_instanced_material_and_update_mesh_tag_table() {
    let mut app = App::new();
    app.init_resource::<LoadedMapAssets>()
        .init_resource::<Assets<StandardMaterial>>()
        .init_resource::<Assets<Q3EnhancedMaterial>>()
        .init_resource::<Assets<Image>>()
        .init_resource::<ModelMaterialCache>()
        .init_resource::<Q3MaterialAnimations>()
        .add_systems(Update, update_dynamic_lightgrid_system);
    app.world_mut().resource_mut::<LoadedMapAssets>().bsp =
        Some(std::sync::Arc::new(multi_cell_bsp()));

    let template = app
        .world_mut()
        .resource_mut::<Assets<Q3EnhancedMaterial>>()
        .add(Q3EnhancedMaterial::default());
    let model = ModelMaterial::Enhanced(template.clone());

    let spawn_player = |app: &mut App, et_x: f32| {
        let root = app
            .world_mut()
            .spawn((
                GlobalTransform::from_translation(et_to_bevy_pos(glam::Vec3::new(et_x, 0.0, 0.0))),
                LightgridLit::default(),
            ))
            .id();
        let child = app
            .world_mut()
            .spawn((
                MeshMaterial3d(template.clone()),
                LightgridTemplate(model.clone()),
                ChildOf(root),
            ))
            .id();
        (root, child)
    };

    let (root_a, child_a) = spawn_player(&mut app, 0.0);
    let (_, child_b) = spawn_player(&mut app, 192.0);
    app.update();

    let mat_a = app
        .world()
        .get::<MeshMaterial3d<Q3EnhancedMaterial>>(child_a)
        .unwrap()
        .0
        .clone();
    let mat_b = app
        .world()
        .get::<MeshMaterial3d<Q3EnhancedMaterial>>(child_b)
        .unwrap()
        .0
        .clone();
    assert_eq!(
        mat_a, mat_b,
        "players in different lightgrid cells must share one instanced Q3 material"
    );
    assert_ne!(mat_a, template);
    assert_eq!(
        app.world().resource::<ModelMaterialCache>().variant_count(),
        0,
        "zero keyed Q3 material variants should be cloned"
    );
    assert_eq!(
        app.world()
            .resource::<ModelMaterialCache>()
            .instanced_variant_count(),
        1
    );
    assert_eq!(
        app.world().resource::<Assets<Q3EnhancedMaterial>>().len(),
        2,
        "only template + 1 shared instanced material"
    );

    let tag_a = app.world().get::<MeshTag>(child_a).expect("tag_a").clone();
    let tag_b = app.world().get::<MeshTag>(child_b).expect("tag_b").clone();
    assert!(tag_a.value > 0 && tag_b.value > 0 && tag_a != tag_b);

    let slot_slice = |app: &App, slot: u32| -> Vec<u8> {
        let img = app
            .world()
            .resource::<Assets<Image>>()
            .get(&ModelMaterialCache::LIGHTGRID_TABLE_TEXTURE_HANDLE)
            .expect("lightgrid table image");
        let off = (slot as usize) * 32;
        img.data.as_ref().unwrap()[off..off + 32].to_vec()
    };
    let bytes_cell0 = slot_slice(&app, tag_a.value);
    assert_ne!(bytes_cell0, slot_slice(&app, tag_b.value));

    // Moving root_a across all cells never clones new materials or swaps MeshMaterial3d/MeshTag.
    for x in [64.0_f32, 128.0, 192.0] {
        app.world_mut()
            .entity_mut(root_a)
            .insert(GlobalTransform::from_translation(et_to_bevy_pos(
                glam::Vec3::new(x, 0.0, 0.0),
            )));
        app.update();
        assert_eq!(
            app.world()
                .get::<MeshMaterial3d<Q3EnhancedMaterial>>(child_a)
                .unwrap()
                .0,
            mat_a
        );
        assert_eq!(app.world().get::<MeshTag>(child_a).unwrap(), &tag_a);
    }
    assert_eq!(
        app.world().resource::<Assets<Q3EnhancedMaterial>>().len(),
        2
    );
    assert_eq!(
        app.world().resource::<ModelMaterialCache>().variant_count(),
        0
    );
    assert_ne!(
        slot_slice(&app, tag_a.value),
        bytes_cell0,
        "table bytes for root_a must reflect the new lightgrid cell"
    );

    // Late attachment under root_a inherits the shared instanced material and root_a's MeshTag.
    let late = app
        .world_mut()
        .spawn((
            MeshMaterial3d(template),
            LightgridTemplate(model),
            ChildOf(root_a),
        ))
        .id();
    app.update();
    assert_eq!(
        app.world()
            .get::<MeshMaterial3d<Q3EnhancedMaterial>>(late)
            .unwrap()
            .0,
        mat_a
    );
    assert_eq!(app.world().get::<MeshTag>(late).unwrap(), &tag_a);
}

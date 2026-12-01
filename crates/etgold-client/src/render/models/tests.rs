use super::*;

#[test]
fn converts_evaluated_mesh_zup_to_bevy_yup() {
    let eval = EvaluatedMesh {
        positions: vec![
            glam::Vec3::new(10.0, 20.0, 30.0),
            glam::Vec3::new(0.0, 1.0, 0.0),
            glam::Vec3::new(0.0, 0.0, 1.0),
        ],
        normals: vec![glam::Vec3::Z; 3],
        uvs: vec![glam::Vec2::ZERO; 3],
        indices: vec![0, 1, 2],
    };
    let mesh = evaluated_mesh_to_bevy_mesh(&eval);
    assert_eq!(mesh.count_vertices(), 3);
    // Q3/W:ET CW model winding is flipped to Bevy CCW front-face winding.
    let Some(Indices::U32(indices)) = mesh.indices() else {
        panic!("expected U32 indices");
    };
    assert_eq!(indices, &[0, 2, 1]);
}

#[test]
fn evaluated_mesh_flips_q3_cw_triangles_to_outward_ccw_winding() {
    // A Z-up triangle facing +Z with Q3 CW winding: (0,0,0), (0,1,0), (1,0,0).
    // Cross((p1-p0), (p2-p0)) = (0,1,0) x (1,0,0) = (0,0,-1) (opposite normal +Z).
    // After CW->CCW flip and et_to_bevy_pos, the Bevy geometric normal must align with +Y.
    let eval = EvaluatedMesh {
        positions: vec![
            glam::Vec3::new(0.0, 0.0, 0.0),
            glam::Vec3::new(0.0, 1.0, 0.0),
            glam::Vec3::new(1.0, 0.0, 0.0),
        ],
        normals: vec![glam::Vec3::Z; 3],
        uvs: vec![glam::Vec2::ZERO; 3],
        indices: vec![0, 1, 2],
    };
    let mesh = evaluated_mesh_to_bevy_mesh(&eval);
    let Some(VertexAttributeValues::Float32x3(pos)) = mesh.attribute(Mesh::ATTRIBUTE_POSITION)
    else {
        panic!("positions");
    };
    let Some(Indices::U32(idx)) = mesh.indices() else {
        panic!("indices");
    };
    let p0 = Vec3::from_array(pos[idx[0] as usize]);
    let p1 = Vec3::from_array(pos[idx[1] as usize]);
    let p2 = Vec3::from_array(pos[idx[2] as usize]);
    let geom_n = (p1 - p0).cross(p2 - p0).normalize();
    assert!(
        geom_n.dot(Vec3::Y) > 0.99,
        "expected outward +Y CCW normal, got {geom_n:?}"
    );
}

#[test]
fn update_bevy_mesh_in_place_updates_positions_and_normals_without_rebuilding_uvs() {
    let initial = EvaluatedMesh {
        positions: vec![
            glam::Vec3::new(1.0, 2.0, 3.0),
            glam::Vec3::new(4.0, 5.0, 6.0),
            glam::Vec3::new(7.0, 8.0, 9.0),
        ],
        normals: vec![glam::Vec3::Z; 3],
        uvs: vec![
            glam::Vec2::new(0.1, 0.2),
            glam::Vec2::new(0.3, 0.4),
            glam::Vec2::new(0.5, 0.6),
        ],
        indices: vec![0, 1, 2],
    };
    let mut mesh = evaluated_mesh_to_bevy_mesh(&initial);
    let pos_ptr_before = match mesh.attribute(Mesh::ATTRIBUTE_POSITION) {
        Some(VertexAttributeValues::Float32x3(v)) => v.as_ptr(),
        _ => panic!("expected Float32x3 position attribute"),
    };

    let next = EvaluatedMesh {
        positions: vec![
            glam::Vec3::new(10.0, 20.0, 30.0),
            glam::Vec3::new(40.0, 50.0, 60.0),
            glam::Vec3::new(70.0, 80.0, 90.0),
        ],
        normals: vec![glam::Vec3::X; 3],
        uvs: vec![glam::Vec2::ZERO; 3],
        indices: vec![0, 1, 2],
    };
    update_bevy_mesh_in_place(&mut mesh, &next);

    let (pos_ptr_after, first_pos) = match mesh.attribute(Mesh::ATTRIBUTE_POSITION) {
        Some(VertexAttributeValues::Float32x3(v)) => (v.as_ptr(), v[0]),
        _ => panic!("expected Float32x3 position attribute"),
    };
    assert_eq!(pos_ptr_before, pos_ptr_after, "buffer mutated in place");
    assert_eq!(first_pos, et_to_bevy_pos(next.positions[0]).to_array());

    let first_norm = match mesh.attribute(Mesh::ATTRIBUTE_NORMAL) {
        Some(VertexAttributeValues::Float32x3(v)) => v[0],
        _ => panic!("expected Float32x3 normal attribute"),
    };
    assert_eq!(first_norm, et_to_bevy_normal(glam::Vec3::X).to_array());

    // UVs from the initial mesh remain untouched when updating in place.
    let first_uv = match mesh.attribute(Mesh::ATTRIBUTE_UV_0) {
        Some(VertexAttributeValues::Float32x2(v)) => v[0],
        _ => panic!("expected Float32x2 uv attribute"),
    };
    assert_eq!(first_uv, [0.1, 0.2]);
}

#[test]
fn skinned_prefix_update_writes_only_the_lod_prefix_and_swizzles_unit_normals() {
    let initial = EvaluatedMesh {
        positions: vec![glam::Vec3::ONE; 4],
        normals: vec![glam::Vec3::Z; 4],
        uvs: vec![glam::Vec2::ZERO; 4],
        indices: vec![0, 1, 2, 1, 2, 3],
    };
    let mut mesh = evaluated_mesh_to_bevy_mesh(&initial);
    let positions = [
        glam::Vec3::new(1.0, 2.0, 3.0),
        glam::Vec3::new(4.0, 5.0, 6.0),
    ];
    let normals = [glam::Vec3::X, glam::Vec3::Y];
    assert!(update_bevy_mesh_skinned_prefix_in_place(
        &mut mesh, &positions, &normals
    ));

    let Some(VertexAttributeValues::Float32x3(pos)) = mesh.attribute(Mesh::ATTRIBUTE_POSITION)
    else {
        panic!("expected Float32x3 position attribute");
    };
    assert_eq!(pos.len(), 4);
    assert_eq!(pos[1], et_to_bevy_pos(positions[1]).to_array());
    // Vertices past the LOD prefix keep their previous contents.
    assert_eq!(pos[3], et_to_bevy_pos(glam::Vec3::ONE).to_array());
    let Some(VertexAttributeValues::Float32x3(nrm)) = mesh.attribute(Mesh::ATTRIBUTE_NORMAL)
    else {
        panic!("expected Float32x3 normal attribute");
    };
    assert_eq!(nrm[0], et_to_bevy_normal(glam::Vec3::X).to_array());
    assert_eq!(nrm[1], et_to_bevy_normal(glam::Vec3::Y).to_array());
    assert_eq!(nrm[2], et_to_bevy_normal(glam::Vec3::Z).to_array());

    // Inputs longer than the mesh (or mismatched) are rejected.
    let too_many = [glam::Vec3::ZERO; 5];
    assert!(!update_bevy_mesh_skinned_prefix_in_place(
        &mut mesh, &too_many, &too_many
    ));
    assert!(!update_bevy_mesh_skinned_prefix_in_place(
        &mut mesh,
        &positions,
        &normals[..1]
    ));
}

#[test]
fn md3_surfaces_with_deform_shaders_register_model_deforms() {
    use etgold_models::{Md3Frame, Md3Shader, Md3Surface, Md3Vertex};
    let mut lib = ShaderLibrary::new();
    lib.add_script(
        r"
        models/mapobjects/cmarker/cflag_axis
        {
            cull disable
            deformVertexes wave 194 sin 0 3 0 0.4
            {
                map models/mapobjects/cmarker/cflag_axis.tga
                rgbGen lightingDiffuse
            }
        }
        models/mapobjects/cmarker/pole
        {
            { map models/mapobjects/cmarker/pole.tga }
        }
        ",
    );
    let surface = |name: &str, shader: &str| Md3Surface {
        name: name.to_owned(),
        flags: 0,
        num_frames: 1,
        num_verts: 3,
        shaders: vec![Md3Shader {
            name: shader.to_owned(),
            shader_index: 0,
        }],
        triangles: vec![[0, 1, 2]],
        uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
        vertices: [[0, 0, 0], [640, 0, 0], [0, 0, 640]]
            .map(|xyz| Md3Vertex {
                xyz,
                normal_encoded: 0,
            })
            .to_vec(),
    };
    let model = Md3Model {
        name: "flag".to_owned(),
        flags: 0,
        num_tags: 0,
        frames: vec![Md3Frame {
            mins: glam::Vec3::ZERO,
            maxs: glam::Vec3::splat(10.0),
            local_origin: glam::Vec3::ZERO,
            radius: 10.0,
            name: "frame0".to_owned(),
        }],
        tag_names: Vec::new(),
        tag_poses: Vec::new(),
        surfaces: vec![
            surface("flag", "models/mapobjects/cmarker/cflag_axis"),
            surface("pole", "models/mapobjects/cmarker/pole"),
        ],
    };

    let mut meshes = Assets::<Mesh>::default();
    let mut std_mats = Assets::<StandardMaterial>::default();
    let mut q3_mats = Assets::<Q3EnhancedMaterial>::default();
    let mut anims = Q3MaterialAnimations::default();
    let mut images = Assets::<Image>::default();
    let mut textures = TextureCache::default();
    let settings = RenderSettings::default();
    let mut ctx = Q3ModelAssetCtx {
        meshes: &mut meshes,
        materials: &mut std_mats,
        q3_materials: &mut q3_mats,
        material_animations: &mut anims,
        images: &mut images,
        textures: &mut textures,
        vfs: None,
        shaders: Some(&lib),
        settings: &settings,
        material_cache: None,
    };
    let parts = md3_parts_q3(&model, 0, None, &mut ctx);
    assert_eq!(parts.len(), 2);
    // Only the waving flag surface is driven by the CPU deform system.
    assert_eq!(anims.model_deforms.len(), 1);
    let deform = anims
        .model_deforms
        .get(&parts[0].0.id())
        .expect("flag surface registered");
    assert_eq!(deform.surface.et_positions.len(), 3);
    assert!(!anims.model_deforms.contains_key(&parts[1].0.id()));
}

#[test]
fn q3_model_shader_selection_routes_scripted_shaders_to_enhanced_material() {
    let mut lib = ShaderLibrary::new();
    lib.add_script(
        r#"
        models/weapons2/mp40/f_mp40
        {
            cull disable
            {
                map models/weapons2/mp40/f_mp40.tga
                blendFunc GL_ONE GL_ONE
            }
        }
        models/players/visor_glass
        {
            surfaceparm trans
            {
                map models/players/visor.tga
                blendFunc blend
                tcMod scroll 0.1 0.0
            }
        }
        models/common/nodraw
        {
            surfaceparm nodraw
        }
        "#,
    );

    let mut meshes = Assets::<Mesh>::default();
    let mut std_mats = Assets::<StandardMaterial>::default();
    let mut q3_mats = Assets::<Q3EnhancedMaterial>::default();
    let mut anims = Q3MaterialAnimations::default();
    let mut images = Assets::<Image>::default();
    let mut textures = TextureCache::default();
    let settings = RenderSettings::default();

    let mut ctx = Q3ModelAssetCtx {
        meshes: &mut meshes,
        materials: &mut std_mats,
        q3_materials: &mut q3_mats,
        material_animations: &mut anims,
        images: &mut images,
        textures: &mut textures,
        vfs: None,
        shaders: Some(&lib),
        settings: &settings,
        material_cache: None,
    };

    // Scripted additive muzzle flash -> Q3EnhancedMaterial with AlphaMode::Add & unlit.
    let flash = model_material_q3(&mut ctx, "models/weapons2/mp40/f_mp40").expect("flash");
    match &flash {
        ModelMaterial::Enhanced(h) => {
            let mat = ctx.q3_materials.get(h).expect("q3 flash mat");
            assert_eq!(mat.base.alpha_mode, AlphaMode::Add);
            assert!(mat.base.unlit);
            assert!(!flash.receives_lightgrid(ctx.materials, ctx.q3_materials));
        }
        ModelMaterial::Standard(_) => panic!("expected Q3EnhancedMaterial for scripted flash"),
    }

    // Scripted blend glass with tcMod -> Q3EnhancedMaterial with AlphaMode::Blend & tc_mod_a.
    let visor = model_material_q3(&mut ctx, "models/players/visor_glass").expect("visor");
    match &visor {
        ModelMaterial::Enhanced(h) => {
            let mat = ctx.q3_materials.get(h).expect("q3 visor mat");
            assert_eq!(mat.base.alpha_mode, AlphaMode::Blend);
            assert!(mat.extension.params.is_animated());
        }
        ModelMaterial::Standard(_) => panic!("expected Q3EnhancedMaterial for scripted visor"),
    }

    // Nodraw shader -> None.
    assert!(model_material_q3(&mut ctx, "models/common/nodraw").is_none());

    // Unscripted bare texture -> neutral plain Q3 material (StandardMaterial look plus SDR
    // grading) receiving lightgrid; opaque back-face culled without alpha pixels.
    let bare = model_material_q3(&mut ctx, "models/props/crate.tga").expect("bare");
    match &bare {
        ModelMaterial::Enhanced(h) => {
            let mat = ctx.q3_materials.get(h).expect("plain mat");
            assert_eq!(mat.base.alpha_mode, AlphaMode::Opaque);
            assert_eq!(mat.base.cull_mode, Some(Face::Back));
            assert!(!mat.base.double_sided);
            assert_eq!(mat.extension.params.layers[0].modes.z, 0);
        }
        ModelMaterial::Standard(_) => panic!("expected plain Q3EnhancedMaterial"),
    }
    assert!(bare.receives_lightgrid(ctx.materials, ctx.q3_materials));

    // Without a cache every call builds a fresh, caller-owned material.
    let again = model_material_q3(&mut ctx, "models/props/crate.tga").expect("bare");
    assert!(!same_material(&bare, &again));
}

fn same_material(a: &ModelMaterial, b: &ModelMaterial) -> bool {
    match (a, b) {
        (ModelMaterial::Standard(a), ModelMaterial::Standard(b)) => a == b,
        (ModelMaterial::Enhanced(a), ModelMaterial::Enhanced(b)) => a == b,
        _ => false,
    }
}

#[test]
fn cached_model_materials_share_templates_variants_and_placeholder() {
    let mut lib = ShaderLibrary::new();
    lib.add_script(
        r#"
        models/players/body
        {
            {
                map models/players/body.tga
                rgbGen lightingDiffuse
            }
        }
        "#,
    );
    let mut meshes = Assets::<Mesh>::default();
    let mut std_mats = Assets::<StandardMaterial>::default();
    let mut q3_mats = Assets::<Q3EnhancedMaterial>::default();
    let mut anims = Q3MaterialAnimations::default();
    let mut images = Assets::<Image>::default();
    let mut textures = TextureCache::default();
    let settings = RenderSettings::default();
    let mut cache = ModelMaterialCache::default();
    let mut ctx = Q3ModelAssetCtx {
        meshes: &mut meshes,
        materials: &mut std_mats,
        q3_materials: &mut q3_mats,
        material_animations: &mut anims,
        images: &mut images,
        textures: &mut textures,
        vfs: None,
        shaders: Some(&lib),
        settings: &settings,
        material_cache: Some(&mut cache),
    };

    // Every instance / LOD of the same surface shader resolves to one template handle
    // (case- and slash-insensitive), without building a new asset.
    let a = model_material_q3(&mut ctx, "models/players/body").expect("body");
    let assets_after_first = ctx.q3_materials.len();
    let b = model_material_q3(&mut ctx, " Models\\Players\\BODY ").expect("body");
    assert!(same_material(&a, &b));
    assert_eq!(ctx.q3_materials.len(), assets_after_first);
    let bare = model_material_q3(&mut ctx, "models/props/crate.tga").expect("bare");
    let bare_again = model_material_q3(&mut ctx, "models/props/crate.tga").expect("bare");
    assert!(same_material(&bare, &bare_again));
    assert!(!same_material(&a, &bare));

    // Per-team capsule materials are cached per key.
    let axis = plain_model_material(&mut ctx, "*capsule/axis", StandardMaterial::default());
    let axis2 = plain_model_material(&mut ctx, "*capsule/axis", StandardMaterial::default());
    let allies = plain_model_material(&mut ctx, "*capsule/allies", StandardMaterial::default());
    assert!(same_material(&axis, &axis2));
    assert!(!same_material(&axis, &allies));

    // One shared missing-model placeholder.
    let (mesh1, mat1) = missing_model_placeholder(&mut ctx);
    let (mesh2, mat2) = missing_model_placeholder(&mut ctx);
    assert_eq!((mesh1, mat1), (mesh2, mat2));

    // Lightgrid variants are shared per bucket and never mutate the template.
    let ModelMaterial::Enhanced(template) = a.clone() else {
        panic!("expected Q3EnhancedMaterial template");
    };
    let template_color = ctx.q3_materials.get(&template).unwrap().base.base_color;
    let key = LightgridVariantKey::flat(Color::srgb(0.5, 0.25, 0.25));
    let cache = ctx.material_cache.as_deref_mut().expect("cache");
    let v1 = a.lightgrid_variant(
        key,
        key,
        cache,
        ctx.materials,
        ctx.q3_materials,
        ctx.material_animations,
    );
    let v2 = b.lightgrid_variant(
        key,
        key,
        cache,
        ctx.materials,
        ctx.q3_materials,
        ctx.material_animations,
    );
    assert!(same_material(&v1, &v2));
    assert!(!same_material(&v1, &a));
    assert_eq!(
        ctx.q3_materials.get(&template).unwrap().base.base_color,
        template_color
    );
}

#[test]
fn identity_tag_converts_to_unit_transform() {
    let tag = TagTransform {
        name: "tag_weapon".to_string(),
        origin: glam::Vec3::new(1.0, 2.0, 3.0),
        axis: glam::Mat3::IDENTITY,
    };
    let tf = tag_transform_to_bevy(&tag);
    assert!((tf.translation - Vec3::new(1.0, 3.0, -2.0)).length() < 1e-5);
    assert!(tf.rotation.is_normalized());
}

#[test]
fn unscripted_model_materials_use_opaque_unless_texture_has_alpha() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("etgold_models_alpha_{unique}"));
    let dir = root.join("etmain/models/props");
    std::fs::create_dir_all(&dir).expect("create temp vfs dir");

    let opaque_img = image::RgbaImage::from_pixel(2, 2, image::Rgba([120, 140, 100, 255]));
    opaque_img
        .save(dir.join("opaque_crate.png"))
        .expect("write opaque png");
    let mut cutout_img = image::RgbaImage::from_pixel(2, 2, image::Rgba([80, 160, 60, 255]));
    cutout_img.put_pixel(0, 0, image::Rgba([0, 0, 0, 0]));
    cutout_img
        .save(dir.join("leaf_cutout.png"))
        .expect("write cutout png");

    let vfs =
        Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain")).expect("mount temp VFS");
    let mut meshes = Assets::<Mesh>::default();
    let mut std_mats = Assets::<StandardMaterial>::default();
    let mut q3_mats = Assets::<Q3EnhancedMaterial>::default();
    let mut anims = Q3MaterialAnimations::default();
    let mut images = Assets::<Image>::default();
    let mut textures = TextureCache::default();
    let settings = RenderSettings::default();

    {
        let mut ctx = Q3ModelAssetCtx {
            meshes: &mut meshes,
            materials: &mut std_mats,
            q3_materials: &mut q3_mats,
            material_animations: &mut anims,
            images: &mut images,
            textures: &mut textures,
            vfs: Some(&vfs),
            shaders: None,
            settings: &settings,
            material_cache: None,
        };
        let ModelMaterial::Enhanced(opaque_h) =
            model_material_q3(&mut ctx, "models/props/opaque_crate").expect("opaque q3")
        else {
            panic!("expected Enhanced");
        };
        let opaque_mat = ctx.q3_materials.get(&opaque_h).expect("opaque mat");
        assert_eq!(opaque_mat.base.alpha_mode, AlphaMode::Opaque);
        assert_eq!(opaque_mat.base.cull_mode, Some(Face::Back));
        assert!(!opaque_mat.base.double_sided);

        let ModelMaterial::Enhanced(cutout_h) =
            model_material_q3(&mut ctx, "models/props/leaf_cutout").expect("cutout q3")
        else {
            panic!("expected Enhanced");
        };
        let cutout_mat = ctx.q3_materials.get(&cutout_h).expect("cutout mat");
        assert_eq!(cutout_mat.base.alpha_mode, AlphaMode::Mask(0.5));
        assert_eq!(cutout_mat.base.cull_mode, None);
        assert!(cutout_mat.base.double_sided);
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn scale_and_tag_pose_sanitize_non_finite_and_degenerate_inputs() {
    assert_eq!(
        et_scale_to_bevy(glam::Vec3::new(f32::NAN, f32::INFINITY, 0.0)),
        Vec3::ONE
    );
    assert_eq!(
        et_scale_to_bevy(glam::Vec3::new(1e-6, -2.5, 3.0)),
        Vec3::new(1.0, 3.0, 2.5)
    );

    let bad_tag = TagPose {
        origin: glam::Vec3::new(f32::NAN, f32::INFINITY, 5.0),
        axis: glam::Mat3::from_cols(
            glam::Vec3::splat(f32::NAN),
            glam::Vec3::ZERO,
            glam::Vec3::splat(f32::INFINITY),
        ),
    };
    let tf = tag_pose_to_bevy(&bad_tag);
    assert_eq!(tf.translation, Vec3::ZERO);
    assert_eq!(tf.rotation, Quat::IDENTITY);
    assert!(tf.translation.is_finite() && tf.rotation.is_finite());
}

#[test]
fn evaluated_mesh_generates_mikktspace_tangents_with_consistent_handedness_and_fallback() {
    // Standard UV orientation on a +Z (Bevy +Y) face with Q3 CW indices `[0, 1, 2]`:
    // +U maps to +X (Bevy +X), +V maps to -Y (Bevy +Z), so `-dP/dv = (0, 0, -1)`.
    let standard = EvaluatedMesh {
        positions: vec![
            glam::Vec3::new(0.0, 0.0, 0.0),
            glam::Vec3::new(10.0, 0.0, 0.0),
            glam::Vec3::new(0.0, -10.0, 0.0),
        ],
        normals: vec![glam::Vec3::Z; 3],
        uvs: vec![
            glam::Vec2::new(0.0, 0.0),
            glam::Vec2::new(1.0, 0.0),
            glam::Vec2::new(0.0, 1.0),
        ],
        indices: vec![0, 1, 2],
    };
    let mesh = evaluated_mesh_to_bevy_mesh(&standard);
    let Some(VertexAttributeValues::Float32x4(tangents)) =
        mesh.attribute(Mesh::ATTRIBUTE_TANGENT)
    else {
        panic!("MD3/MDC mesh must include ATTRIBUTE_TANGENT");
    };
    assert_eq!(tangents.len(), 3);
    for &t in tangents {
        let dir = Vec3::new(t[0], t[1], t[2]);
        assert!((dir.length() - 1.0).abs() < 1e-4, "unit tangent: {t:?}");
        assert!(dir.dot(Vec3::Y).abs() < 1e-4, "orthogonal to +Y: {t:?}");
        assert!(dir.dot(Vec3::X) > 0.99, "aligned with +dP/du: {t:?}");
        let bitangent = Vec3::Y.cross(dir) * t[3];
        assert!(
            bitangent.dot(Vec3::NEG_Z) > 0.99,
            "Bevy bitangent B = w*(N×T) must align with -dP/dv (-Z), got {bitangent:?} (w={})",
            t[3]
        );
    }

    // Mirrored V (`+V` along Bevy `-Z`, `-dP/dv = +Z`) flips handedness `w` to -1.0.
    let mirrored = EvaluatedMesh {
        uvs: vec![
            glam::Vec2::new(0.0, 0.0),
            glam::Vec2::new(1.0, 0.0),
            glam::Vec2::new(0.0, -1.0),
        ],
        ..standard.clone()
    };
    let mirrored_mesh = evaluated_mesh_to_bevy_mesh(&mirrored);
    let Some(VertexAttributeValues::Float32x4(m_tangents)) =
        mirrored_mesh.attribute(Mesh::ATTRIBUTE_TANGENT)
    else {
        panic!("mirrored mesh tangents");
    };
    for &t in m_tangents {
        let dir = Vec3::new(t[0], t[1], t[2]);
        let bitangent = Vec3::Y.cross(dir) * t[3];
        assert!(
            bitangent.dot(Vec3::Z) > 0.99,
            "mirrored UV bitangent must align with -dP/dv (+Z), got {bitangent:?} (w={})",
            t[3]
        );
    }

    // Degenerate zero-area UVs must still yield finite, unit, orthogonal fallback tangents.
    let degenerate = EvaluatedMesh {
        uvs: vec![glam::Vec2::ZERO; 3],
        ..standard
    };
    let degen_mesh = evaluated_mesh_to_bevy_mesh(&degenerate);
    let Some(VertexAttributeValues::Float32x4(d_tangents)) =
        degen_mesh.attribute(Mesh::ATTRIBUTE_TANGENT)
    else {
        panic!("degenerate mesh fallback tangents");
    };
    assert_eq!(d_tangents.len(), 3);
    for &t in d_tangents {
        let dir = Vec3::new(t[0], t[1], t[2]);
        assert!(dir.is_finite() && t[3].is_finite());
        assert!((dir.length() - 1.0).abs() < 1e-4);
        assert!(dir.dot(Vec3::Y).abs() < 1e-4);
        assert!((t[3].abs() - 1.0).abs() < 1e-4);
    }
}

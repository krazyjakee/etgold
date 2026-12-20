use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, VertexAttributeValues};
use bevy::prelude::*;
use bevy::render::render_resource::Face;
use etgold_models::{EvaluatedMesh, Md3Model, SkinMapping, TagPose, TagTransform};
use etgold_shader::ShaderLibrary;
use etgold_vfs::Vfs;

use super::*;
use crate::render::bsp_loader::TextureCache;
use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};
use crate::render::material::{
    LightgridVariantKey, ModelMaterialCache, Q3EnhancedMaterial, Q3MaterialAnimations,
    plain_q3_material,
};
use crate::render::presets::RenderSettings;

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
    let Some(VertexAttributeValues::Float32x3(nrm)) = mesh.attribute(Mesh::ATTRIBUTE_NORMAL) else {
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
    // Stock construction markers have no embedded shaders. The support
    // must still draw when its only material comes from a separate skin.
    let mut support = Md3Model::from_bytes(&synthetic_static_md3_bytes()).unwrap();
    support.surfaces[0].name = "tools".into();
    support.surfaces[0].shaders[0].name.clear();
    let skin = SkinMapping::parse("tools,models/mapobjects/cmarker/pole").unwrap();
    let support_parts = md3_parts_q3_or_custom(&support, 0, Some(&skin), None, &mut ctx);
    assert_eq!(support_parts.len(), 1);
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

    let vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain")).expect("mount temp VFS");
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
    let Some(VertexAttributeValues::Float32x4(tangents)) = mesh.attribute(Mesh::ATTRIBUTE_TANGENT)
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

struct TempModelVfsDir(std::path::PathBuf);

impl TempModelVfsDir {
    fn new(label: &str) -> Self {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "etgold-client-glb-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write_pk3(&self, rel_path: &str, entries: &[(&str, &[u8])]) {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        use zip::{CompressionMethod, ZipWriter};

        let full = self.0.join(rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let file = std::fs::File::create(&full).unwrap();
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for &(name, bytes) in entries {
            writer.start_file(name, opts).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    }
}

impl Drop for TempModelVfsDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn synthetic_static_md3_bytes() -> Vec<u8> {
    use etgold_models::{Md3Limits, Md3StaticModel, Md3StaticSurface};

    let model = Md3StaticModel {
        name: "models/multiplayer/medpack/medpack.md3".to_owned(),
        surfaces: vec![Md3StaticSurface {
            name: "medpack".to_owned(),
            shader: "models/multiplayer/medpack/medpack".to_owned(),
            positions: vec![
                glam::Vec3::new(0.0, 0.0, 0.0),
                glam::Vec3::new(0.0, 12.0, 0.0),
                glam::Vec3::new(12.0, 0.0, 0.0),
            ],
            normals: vec![glam::Vec3::Z; 3],
            uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            triangles: vec![[0, 1, 2]],
        }],
        tags: Vec::new(),
    };
    model.to_bytes(&Md3Limits::default()).expect("write md3")
}

fn synthetic_quad_glb_bytes() -> Vec<u8> {
    let mut png = Vec::new();
    let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([180, 90, 60, 255]));
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("encode png");

    let positions: [[f32; 3]; 4] = [
        [-4.0, 0.0, -4.0],
        [4.0, 0.0, -4.0],
        [4.0, 0.0, 4.0],
        [-4.0, 0.0, 4.0],
    ];
    let normals: [[f32; 3]; 4] = [[0.0, 1.0, 0.0]; 4];
    let uvs: [[f32; 2]; 4] = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
    let indices: [u16; 6] = [0, 2, 1, 0, 3, 2];

    let mut bin = Vec::new();
    let mut views = Vec::new();
    let mut push = |bytes: &[u8]| {
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        views.push((bin.len(), bytes.len()));
        bin.extend_from_slice(bytes);
    };
    push(
        &positions
            .iter()
            .flatten()
            .flat_map(|f| f.to_le_bytes())
            .collect::<Vec<_>>(),
    );
    push(
        &normals
            .iter()
            .flatten()
            .flat_map(|f| f.to_le_bytes())
            .collect::<Vec<_>>(),
    );
    push(
        &uvs.iter()
            .flatten()
            .flat_map(|f| f.to_le_bytes())
            .collect::<Vec<_>>(),
    );
    push(
        &indices
            .iter()
            .flat_map(|i| i.to_le_bytes())
            .collect::<Vec<_>>(),
    );
    push(&png);
    while bin.len() % 4 != 0 {
        bin.push(0);
    }
    let view_json: Vec<String> = views
        .iter()
        .map(|(o, l)| format!(r#"{{"buffer":0,"byteOffset":{o},"byteLength":{l}}}"#))
        .collect();
    let json = format!(
        r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],
"nodes":[{{"name":"medpack_node","mesh":0}}],
"meshes":[{{"name":"medpack_mesh","primitives":[{{"attributes":{{"POSITION":0,"NORMAL":1,"TEXCOORD_0":2}},"indices":3,"material":0}}]}}],
"materials":[{{
  "name":"models/multiplayer/medpack/medpack",
  "pbrMetallicRoughness":{{
    "baseColorFactor":[0.9,0.8,0.7,1.0],
    "baseColorTexture":{{"index":0}},
    "metallicFactor":0.35,
    "roughnessFactor":0.65
  }},
  "normalTexture":{{"index":0}},
  "doubleSided":true
}}],
"textures":[{{"source":0}}],
"images":[{{"bufferView":4,"mimeType":"image/png"}}],
"accessors":[
{{"bufferView":0,"componentType":5126,"count":4,"type":"VEC3","min":[-4,0,-4],"max":[4,0,4]}},
{{"bufferView":1,"componentType":5126,"count":4,"type":"VEC3"}},
{{"bufferView":2,"componentType":5126,"count":4,"type":"VEC2"}},
{{"bufferView":3,"componentType":5123,"count":6,"type":"SCALAR"}}],
"bufferViews":[{}],
"buffers":[{{"byteLength":{}}}]}}"#,
        view_json.join(","),
        bin.len()
    );
    let mut json = json.into_bytes();
    while json.len() % 4 != 0 {
        json.push(b' ');
    }
    let total = 12 + 8 + json.len() + 8 + bin.len();
    let mut glb = Vec::with_capacity(total);
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&(total as u32).to_le_bytes());
    glb.extend_from_slice(&(json.len() as u32).to_le_bytes());
    glb.extend_from_slice(b"JSON");
    glb.extend_from_slice(&json);
    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(b"BIN\0");
    glb.extend_from_slice(&bin);
    glb
}

#[test]
fn glb_override_respects_cl_model_overrides_and_maps_pbr_and_remap_source() {
    let dir = TempModelVfsDir::new("toggle");
    let md3 = synthetic_static_md3_bytes();
    let glb = synthetic_quad_glb_bytes();
    dir.write_pk3(
        "etmain/pak_test.pk3",
        &[
            ("models/multiplayer/medpack/medpack.md3", &md3),
            ("models/multiplayer/medpack/medpack.glb", &glb),
        ],
    );
    let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&dir.0, "", "etmain")).unwrap();
    let lib = ShaderLibrary::new();

    let mut meshes = Assets::<Mesh>::default();
    let mut std_mats = Assets::<StandardMaterial>::default();
    let mut q3_mats = Assets::<Q3EnhancedMaterial>::default();
    let mut anims = Q3MaterialAnimations::default();
    let mut images = Assets::<Image>::default();
    let mut textures = TextureCache::default();
    let mut model_cache = ModelMaterialCache::default();
    let settings = RenderSettings::default();
    let mut ctx = Q3ModelAssetCtx {
        meshes: &mut meshes,
        materials: &mut std_mats,
        q3_materials: &mut q3_mats,
        material_animations: &mut anims,
        images: &mut images,
        textures: &mut textures,
        vfs: Some(&vfs),
        shaders: Some(&lib),
        settings: &settings,
        material_cache: Some(&mut model_cache),
    };

    let with_override = load_static_model_parts(
        "models/multiplayer/medpack/medpack.md3",
        None,
        None,
        None,
        true,
        &mut ctx,
    )
    .expect("glb override");
    assert!(with_override.used_glb_override);
    assert_eq!(with_override.lods.len(), 1);
    assert_eq!(with_override.lods[0].len(), 1);
    let (glb_mesh_h, glb_mat) = &with_override.lods[0][0];
    assert_eq!(ctx.meshes.get(glb_mesh_h).unwrap().count_vertices(), 4);
    let ModelMaterial::Enhanced(mat_h) = glb_mat else {
        panic!("expected Q3EnhancedMaterial wrapping glTF StandardMaterial");
    };
    let mat = ctx.q3_materials.get(mat_h).unwrap();
    assert!((mat.base.metallic - 0.35).abs() < 1e-5);
    assert!((mat.base.perceptual_roughness - 0.65).abs() < 1e-5);
    assert!(mat.base.base_color_texture.is_some());
    assert!(mat.base.normal_map_texture.is_some());
    assert!(mat.base.double_sided);
    assert_eq!(
        ctx.material_cache
            .as_deref()
            .unwrap()
            .q3_source(mat_h.id())
            .map(|(name, _)| name),
        Some("models/multiplayer/medpack/medpack")
    );

    // `cl_modelOverrides 0` selects the `.md3` (3 vertices) instead of the `.glb` (4 vertices).
    let without_override = load_static_model_parts(
        "models/multiplayer/medpack/medpack.md3",
        None,
        None,
        None,
        false,
        &mut ctx,
    )
    .expect("md3 fallback");
    assert!(!without_override.used_glb_override);
    assert_eq!(
        ctx.meshes
            .get(&without_override.lods[0][0].0)
            .unwrap()
            .count_vertices(),
        3
    );
    // Bounds / radius stay anchored to the MD3 even when the GLB is drawn.
    assert!(
        (with_override.radius(glam::Vec3::ONE) - without_override.radius(glam::Vec3::ONE)).abs()
            < 1e-5
    );
}

#[test]
fn corrupt_glb_falls_back_to_md3_and_glb_only_failure_returns_none() {
    let dir = TempModelVfsDir::new("corrupt");
    let md3 = synthetic_static_md3_bytes();
    dir.write_pk3(
        "etmain/pak_corrupt.pk3",
        &[
            ("models/multiplayer/medpack/medpack.md3", &md3),
            (
                "models/multiplayer/medpack/medpack.glb",
                b"glTF\x02\0\0\0not-a-valid-glb",
            ),
            (
                "models/mapobjects/broken/only.glb",
                b"glTF\x02\0\0\0not-a-valid-glb",
            ),
        ],
    );
    let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&dir.0, "", "etmain")).unwrap();
    let lib = ShaderLibrary::new();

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
        vfs: Some(&vfs),
        shaders: Some(&lib),
        settings: &settings,
        material_cache: None,
    };

    let fallback = load_static_model_parts(
        "models/multiplayer/medpack/medpack.md3",
        None,
        None,
        None,
        true,
        &mut ctx,
    )
    .expect("corrupt glb should fall back to md3");
    assert!(!fallback.used_glb_override);
    assert_eq!(
        ctx.meshes
            .get(&fallback.lods[0][0].0)
            .unwrap()
            .count_vertices(),
        3
    );

    let broken = load_static_model_parts(
        "models/mapobjects/broken/only.md3",
        None,
        None,
        None,
        true,
        &mut ctx,
    );
    assert!(broken.is_none());
}

#[test]
fn glb_skin_override_replaces_named_material_and_honours_nodraw() {
    let dir = TempModelVfsDir::new("skin");
    let glb = synthetic_quad_glb_bytes();
    dir.write_pk3(
        "etmain/pak_skin.pk3",
        &[("models/multiplayer/medpack/medpack.glb", &glb)],
    );
    let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&dir.0, "", "etmain")).unwrap();
    let mut lib = ShaderLibrary::new();
    lib.add_script(
        r#"
        models/custom/nodraw_skin
        {
            surfaceparm nodraw
        }
        models/custom/alt_skin
        {
            {
                map models/custom/alt_skin.tga
                blendFunc GL_ONE GL_ONE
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
    let mut ctx = Q3ModelAssetCtx {
        meshes: &mut meshes,
        materials: &mut std_mats,
        q3_materials: &mut q3_mats,
        material_animations: &mut anims,
        images: &mut images,
        textures: &mut textures,
        vfs: Some(&vfs),
        shaders: Some(&lib),
        settings: &settings,
        material_cache: None,
    };

    let alt_skin = SkinMapping::parse("models/multiplayer/medpack/medpack,models/custom/alt_skin")
        .expect("skin");
    let styled = load_static_model_parts(
        "models/multiplayer/medpack/medpack.md3",
        None,
        Some(&alt_skin),
        None,
        true,
        &mut ctx,
    )
    .expect("styled glb");
    assert!(styled.used_glb_override);
    let ModelMaterial::Enhanced(h) = &styled.lods[0][0].1 else {
        panic!("expected enhanced material");
    };
    assert_eq!(
        ctx.q3_materials.get(h).unwrap().base.alpha_mode,
        AlphaMode::Add
    );

    let nodraw_skin =
        SkinMapping::parse("models/multiplayer/medpack/medpack,models/custom/nodraw_skin")
            .expect("nodraw skin");
    let hidden = load_static_model_parts(
        "models/multiplayer/medpack/medpack.md3",
        None,
        Some(&nodraw_skin),
        None,
        true,
        &mut ctx,
    )
    .expect("nodraw glb");
    assert!(hidden.used_glb_override);
    assert!(hidden.lods[0].is_empty());
}

#[test]
fn cl_model_overrides_cvar_defaults_enabled_and_mirrors_to_render_state() {
    use crate::render::image_quality::RenderCvarState;
    use crate::ui::CvarStore;
    use etgold_cvar::CvarFlags;

    let mut store = CvarStore::default();
    let cvar = store
        .0
        .get("cl_modelOverrides")
        .expect("cl_modelOverrides registered");
    assert_eq!(cvar.value(), "1");
    assert!(cvar.flags().contains(CvarFlags::ARCHIVE));
    assert!(RenderCvarState::from_registry(&store.0).model_overrides);

    store.0.set("cl_modelOverrides", "0").unwrap();
    assert!(!RenderCvarState::from_registry(&store.0).model_overrides);
}

#[test]
fn lower_priority_glb_and_multiframe_md3_do_not_use_glb_override() {
    use etgold_models::{Md3Frame, Md3LodSet, Md3Shader, Md3Surface, Md3Vertex};
    use std::sync::Arc;

    let dir = TempModelVfsDir::new("prio-and-anim");
    let md3 = synthetic_static_md3_bytes();
    let glb = synthetic_quad_glb_bytes();
    dir.write_pk3(
        "etmain/pak0_low.pk3",
        &[("models/multiplayer/medpack/medpack.glb", &glb)],
    );
    dir.write_pk3(
        "etmain/zzz_high.pk3",
        &[("models/multiplayer/medpack/medpack.md3", &md3)],
    );
    let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&dir.0, "", "etmain")).unwrap();
    let lib = ShaderLibrary::new();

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
        vfs: Some(&vfs),
        shaders: Some(&lib),
        settings: &settings,
        material_cache: None,
    };

    // Lower-priority GLB must never shadow a higher-priority MD3.
    let res = load_static_model_parts(
        "models/multiplayer/medpack/medpack.md3",
        None,
        None,
        None,
        true,
        &mut ctx,
    )
    .expect("higher-priority md3");
    assert!(!res.used_glb_override);
    assert_eq!(
        ctx.meshes.get(&res.lods[0][0].0).unwrap().count_vertices(),
        3
    );

    // A multi-frame animated MD3 is never overridden by a static GLB even when prefetched.
    let animated_set = Arc::new(Md3LodSet {
        lods: vec![Md3Model {
            name: "animated".to_owned(),
            flags: 0,
            num_tags: 0,
            frames: vec![
                Md3Frame {
                    mins: glam::Vec3::ZERO,
                    maxs: glam::Vec3::splat(10.0),
                    local_origin: glam::Vec3::ZERO,
                    radius: 10.0,
                    name: "f0".to_owned(),
                },
                Md3Frame {
                    mins: glam::Vec3::ZERO,
                    maxs: glam::Vec3::splat(10.0),
                    local_origin: glam::Vec3::ZERO,
                    radius: 10.0,
                    name: "f1".to_owned(),
                },
            ],
            tag_names: Vec::new(),
            tag_poses: Vec::new(),
            surfaces: vec![Md3Surface {
                name: "s0".to_owned(),
                flags: 0,
                num_frames: 2,
                num_verts: 3,
                shaders: vec![Md3Shader {
                    name: "models/multiplayer/medpack/medpack".to_owned(),
                    shader_index: 0,
                }],
                triangles: vec![[0, 1, 2]],
                uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
                vertices: vec![
                    Md3Vertex {
                        xyz: [0, 0, 0],
                        normal_encoded: 0,
                    };
                    6
                ],
            }],
        }],
    });
    let dir2 = TempModelVfsDir::new("anim-same-pk3");
    dir2.write_pk3(
        "etmain/pak_anim.pk3",
        &[("models/multiplayer/medpack/medpack.glb", &glb)],
    );
    let vfs2 = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&dir2.0, "", "etmain")).unwrap();
    ctx.vfs = Some(&vfs2);
    let anim_res = load_static_model_parts(
        "models/multiplayer/medpack/medpack.md3",
        Some(animated_set),
        None,
        None,
        true,
        &mut ctx,
    )
    .expect("animated md3");
    assert!(!anim_res.used_glb_override);
}

fn sample_eval_triangle() -> EvaluatedMesh {
    EvaluatedMesh {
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
    }
}

#[test]
fn static_mesh_uses_render_world_u16_indices_and_gates_tangents() {
    let eval = sample_eval_triangle();
    let plain = evaluated_static_mesh_to_bevy_mesh(&eval, false);
    assert_eq!(plain.asset_usage, RenderAssetUsages::RENDER_WORLD);
    let Some(Indices::U16(plain_idx)) = plain.indices() else {
        panic!("expected U16 indices for plain static mesh");
    };
    assert_eq!(plain_idx, &[0, 2, 1]);
    assert!(plain.attribute(Mesh::ATTRIBUTE_TANGENT).is_none());

    let normal_mapped = evaluated_static_mesh_to_bevy_mesh(&eval, true);
    assert_eq!(normal_mapped.asset_usage, RenderAssetUsages::RENDER_WORLD);
    assert!(matches!(normal_mapped.indices(), Some(Indices::U16(_))));
    assert!(normal_mapped.attribute(Mesh::ATTRIBUTE_TANGENT).is_some());

    // Meshes exceeding u16::MAX vertices fall back cleanly to Indices::U32.
    let large_indices = build_compact_indices(vec![0, 1, 70_000], 70_001);
    let Indices::U32(large_idx) = large_indices else {
        panic!("expected U32 indices when vertex_count exceeds u16::MAX");
    };
    assert_eq!(large_idx, vec![0, 1, 70_000]);

    // GLB primitive conversion also defaults to RENDER_WORLD + U16 + optional tangents.
    let prim = etgold_models::GlbPrimitive {
        node_name: None,
        mesh_name: None,
        material: None,
        positions: eval.positions.clone(),
        normals: eval.normals.clone(),
        uvs: eval.uvs.clone(),
        colors: None,
        indices: vec![0, 1, 2],
    };
    let glb_plain = glb_primitive_to_bevy_mesh_with_tangents(&prim, false);
    assert_eq!(glb_plain.asset_usage, RenderAssetUsages::RENDER_WORLD);
    let Some(Indices::U16(glb_idx)) = glb_plain.indices() else {
        panic!("expected U16 indices for GLB primitive");
    };
    assert_eq!(glb_idx, &[0, 1, 2]);
    assert!(glb_plain.attribute(Mesh::ATTRIBUTE_TANGENT).is_none());

    let glb_normal = glb_primitive_to_bevy_mesh_with_tangents(&prim, true);
    assert!(glb_normal.attribute(Mesh::ATTRIBUTE_TANGENT).is_some());
}

#[test]
fn baked_building_colors_stay_static_and_foliage_weights_stay_white() {
    use crate::render::visual_lab::ATTRIBUTE_FOLIAGE_SWAY_WEIGHT;

    let eval = sample_eval_triangle();
    let mut prim = etgold_models::GlbPrimitive {
        node_name: Some("etg_baked_wall".to_owned()),
        mesh_name: None,
        material: None,
        positions: eval.positions,
        normals: eval.normals,
        uvs: eval.uvs,
        colors: Some(vec![[0.6, 0.7, 0.8, 0.0]; 3]),
        indices: vec![0, 1, 2],
    };
    let wall = glb_primitive_to_bevy_mesh_with_tangents(&prim, false);
    assert!(wall.attribute(ATTRIBUTE_FOLIAGE_SWAY_WEIGHT).is_none());
    assert!(matches!(
        wall.attribute(Mesh::ATTRIBUTE_COLOR),
        Some(VertexAttributeValues::Float32x4(colors)) if colors[0] == [0.6, 0.7, 0.8, 1.0]
    ));

    prim.node_name = Some("leaves".to_owned());
    let leaves = glb_primitive_to_bevy_mesh_with_tangents(&prim, false);
    assert!(matches!(
        leaves.attribute(ATTRIBUTE_FOLIAGE_SWAY_WEIGHT),
        Some(VertexAttributeValues::Float32(weights)) if weights[0] == 0.6
    ));
    assert!(matches!(
        leaves.attribute(Mesh::ATTRIBUTE_COLOR),
        Some(VertexAttributeValues::Float32x4(colors)) if colors[0] == [1.0; 4]
    ));
}

#[test]
fn model_material_needs_tangents_only_for_normal_or_pom_maps() {
    let mut std_mats = Assets::<StandardMaterial>::default();
    let mut q3_mats = Assets::<Q3EnhancedMaterial>::default();
    let mut images = Assets::<Image>::default();
    let dummy_img = images.add(Image::default());

    let std_plain = ModelMaterial::Standard(std_mats.add(StandardMaterial::default()));
    let std_norm = ModelMaterial::Standard(std_mats.add(StandardMaterial {
        normal_map_texture: Some(dummy_img.clone()),
        ..default()
    }));
    assert!(!std_plain.needs_tangents(&std_mats, &q3_mats));
    assert!(std_norm.needs_tangents(&std_mats, &q3_mats));

    let settings = RenderSettings::default();
    let q3_plain_mat = plain_q3_material(StandardMaterial::default(), &settings);
    let q3_plain = ModelMaterial::Enhanced(q3_mats.add(q3_plain_mat));
    let q3_norm_mat = plain_q3_material(
        StandardMaterial {
            normal_map_texture: Some(dummy_img),
            ..default()
        },
        &settings,
    );
    let q3_norm = ModelMaterial::Enhanced(q3_mats.add(q3_norm_mat));
    assert!(!q3_plain.needs_tangents(&std_mats, &q3_mats));
    assert!(q3_norm.needs_tangents(&std_mats, &q3_mats));
}

#[test]
fn cpu_skinned_body_mesh_drops_color_and_stale_tangent_with_u16_indices() {
    let eval = sample_eval_triangle();
    let mesh = evaluated_cpu_skinned_mesh_to_bevy_mesh(&eval);
    assert_eq!(
        mesh.asset_usage,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD
    );
    assert!(mesh.attribute(Mesh::ATTRIBUTE_POSITION).is_some());
    assert!(mesh.attribute(Mesh::ATTRIBUTE_NORMAL).is_some());
    assert!(mesh.attribute(Mesh::ATTRIBUTE_UV_0).is_some());
    assert!(mesh.attribute(Mesh::ATTRIBUTE_COLOR).is_none());
    assert!(mesh.attribute(Mesh::ATTRIBUTE_TANGENT).is_none());
    let Some(Indices::U16(idx)) = mesh.indices() else {
        panic!("expected compact U16 indices for CPU-skinned mesh");
    };
    assert_eq!(idx, &[0, 2, 1]);
}

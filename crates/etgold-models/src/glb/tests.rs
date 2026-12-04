use super::*;

/// Builds a minimal `.glb`: one node (optionally translated) with a single quad, plus a
/// `tag_test` child node, and an embedded fake PNG referenced by the material.
fn quad_glb(translation: [f32; 3]) -> Vec<u8> {
    let positions: [[f32; 3]; 4] = [
        [-1.0, 0.0, -1.0],
        [1.0, 0.0, -1.0],
        [1.0, 0.0, 1.0],
        [-1.0, 0.0, 1.0],
    ];
    let normals: [[f32; 3]; 4] = [[0.0, 1.0, 0.0]; 4];
    let uvs: [[f32; 2]; 4] = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
    let indices: [u16; 6] = [0, 2, 1, 0, 3, 2];
    let image: &[u8] = b"\x89PNG-not-really";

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
    push(image);
    while bin.len() % 4 != 0 {
        bin.push(0);
    }
    let view_json: Vec<String> = views
        .iter()
        .map(|(o, l)| format!(r#"{{"buffer":0,"byteOffset":{o},"byteLength":{l}}}"#))
        .collect();
    let [tx, ty, tz] = translation;
    let json = format!(
        r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],
"nodes":[{{"name":"body","mesh":0,"translation":[{tx},{ty},{tz}],"children":[1]}},
{{"name":"tag_test","translation":[0,2,0]}}],
"meshes":[{{"name":"quad","primitives":[{{"attributes":{{"POSITION":0,"NORMAL":1,"TEXCOORD_0":2}},"indices":3,"material":0}}]}}],
"materials":[{{"name":"Paper","pbrMetallicRoughness":{{"baseColorTexture":{{"index":0}}}}}}],
"textures":[{{"source":0}}],
"images":[{{"bufferView":4,"mimeType":"image/png"}}],
"accessors":[
{{"bufferView":0,"componentType":5126,"count":4,"type":"VEC3","min":[-1,0,-1],"max":[1,0,1]}},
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
fn reads_quad_with_transform_material_image_and_tag() {
    let scene =
        GlbScene::from_bytes(&quad_glb([0.0, 5.0, 0.0]), &GlbLimits::default()).expect("parse");
    assert_eq!(scene.primitives.len(), 1);
    let prim = &scene.primitives[0];
    assert_eq!(prim.positions[0], Vec3::new(-1.0, 5.0, -1.0));
    assert_eq!(prim.indices, vec![0, 2, 1, 0, 3, 2]);
    assert_eq!(prim.mesh_name.as_deref(), Some("quad"));
    assert_eq!(prim.material, Some(0));
    let material = &scene.materials[0];
    assert_eq!(material.name.as_deref(), Some("Paper"));
    let tex = material.base_color_texture.expect("texture");
    assert_eq!(scene.images[tex.image].mime_type, "image/png");
    assert_eq!(scene.images[tex.image].bytes, b"\x89PNG-not-really");
    assert_eq!(scene.tags.len(), 1);
    assert_eq!(scene.tags[0].origin, Vec3::new(0.0, 7.0, 0.0));
}

#[test]
fn converts_to_id_tech_axes() {
    let mut scene =
        GlbScene::from_bytes(&quad_glb([0.0, 5.0, 0.0]), &GlbLimits::default()).expect("parse");
    scene.convert_to_id_tech_axes();
    // glTF +Y (up) becomes id Tech 3 +Z.
    assert_eq!(scene.primitives[0].normals[0], Vec3::Z);
    assert_eq!(scene.tags[0].origin, Vec3::new(0.0, 0.0, 7.0));
    let axis = scene.tags[0].axis;
    assert!((axis.x_axis - Vec3::X).length() < 1e-6);
    assert!((axis.y_axis - Vec3::Y).length() < 1e-6);
    assert!((axis.z_axis - Vec3::Z).length() < 1e-6);
    let (lo, hi) = scene.bounds().expect("bounds");
    assert_eq!((lo.z, hi.z), (5.0, 5.0));
}

#[test]
fn rejects_garbage_and_truncation_without_panicking() {
    assert!(GlbScene::from_bytes(b"", &GlbLimits::default()).is_err());
    assert!(GlbScene::from_bytes(b"glTF\x02\0\0\0garbage", &GlbLimits::default()).is_err());
    let glb = quad_glb([0.0; 3]);
    for len in (0..glb.len()).step_by(7) {
        let _ = GlbScene::from_bytes(&glb[..len], &GlbLimits::default());
    }
    let mut flipped = glb.clone();
    for i in (20..flipped.len()).step_by(13) {
        flipped[i] ^= 0x5a;
        let _ = GlbScene::from_bytes(&flipped, &GlbLimits::default());
    }
}

#[test]
fn enforces_vertex_limit() {
    let limits = GlbLimits {
        max_vertices: 3,
        ..GlbLimits::default()
    };
    assert!(matches!(
        GlbScene::from_bytes(&quad_glb([0.0; 3]), &limits),
        Err(GlbError::LimitExceeded { .. })
    ));
}

#[test]
fn enforces_file_byte_limit() {
    let glb = quad_glb([0.0; 3]);
    let limits = GlbLimits {
        max_file_bytes: glb.len() - 1,
        ..GlbLimits::default()
    };
    assert!(matches!(
        GlbScene::from_bytes(&glb, &limits),
        Err(GlbError::LimitExceeded {
            what: "file bytes",
            ..
        })
    ));
}

#[test]
fn glb_override_path_matches_only_md3_and_mdc() {
    assert_eq!(
        glb_override_path("models/multiplayer/medpack/medpack.md3").as_deref(),
        Some("models/multiplayer/medpack/medpack.glb")
    );
    assert_eq!(
        glb_override_path("models/mapobjects/crate/CRATE.MDC").as_deref(),
        Some("models/mapobjects/crate/CRATE.glb")
    );
    assert_eq!(glb_override_path("models/players/body.mdm"), None);
    assert_eq!(glb_override_path("models/players/body.mdx"), None);
    assert_eq!(glb_override_path("models/players/body.mds"), None);
}

#[test]
fn parses_pbr_factors_and_auxiliary_textures() {
    let positions: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let uvs: [[f32; 2]; 3] = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
    let indices: [u16; 3] = [0, 1, 2];
    let img = b"\x89PNG-fake";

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
    push(img);
    while bin.len() % 4 != 0 {
        bin.push(0);
    }
    let view_json: Vec<String> = views
        .iter()
        .map(|(o, l)| format!(r#"{{"buffer":0,"byteOffset":{o},"byteLength":{l}}}"#))
        .collect();
    let json = format!(
        r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],
"nodes":[{{"name":"prop","mesh":0}}],
"meshes":[{{"name":"tri","primitives":[{{"attributes":{{"POSITION":0,"TEXCOORD_0":1}},"indices":2,"material":0}}]}}],
"materials":[{{
  "name":"models/multiplayer/medpack/medpack",
  "pbrMetallicRoughness":{{
    "baseColorFactor":[0.8,0.6,0.4,1.0],
    "baseColorTexture":{{"index":0}},
    "metallicFactor":0.25,
    "roughnessFactor":0.75,
    "metallicRoughnessTexture":{{"index":0}}
  }},
  "normalTexture":{{"index":0}},
  "occlusionTexture":{{"index":0}},
  "emissiveFactor":[0.1,0.2,0.3],
  "emissiveTexture":{{"index":0}},
  "alphaMode":"MASK",
  "alphaCutoff":0.4,
  "doubleSided":true
}}],
"textures":[{{"source":0}}],
"images":[{{"bufferView":3,"mimeType":"image/png"}}],
"accessors":[
{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]}},
{{"bufferView":1,"componentType":5126,"count":3,"type":"VEC2"}},
{{"bufferView":2,"componentType":5123,"count":3,"type":"SCALAR"}}],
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

    let scene = GlbScene::from_bytes(&glb, &GlbLimits::runtime_prop()).expect("parse");
    let mat = &scene.materials[0];
    assert_eq!(mat.metallic_factor, 0.25);
    assert_eq!(mat.roughness_factor, 0.75);
    assert_eq!(mat.emissive_factor, [0.1, 0.2, 0.3]);
    assert!(mat.metallic_roughness_texture.is_some());
    assert!(mat.normal_texture.is_some());
    assert!(mat.occlusion_texture.is_some());
    assert!(mat.emissive_texture.is_some());
    assert_eq!(mat.alpha_mode, GlbAlphaMode::Mask);
    assert!((mat.alpha_cutoff - 0.4).abs() < 1e-6);
    assert!(mat.double_sided);
}

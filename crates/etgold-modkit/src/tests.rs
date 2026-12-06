//! End-to-end tests: a GLB generated in-test is built into a pk3, which is then read back.

use std::io::Read;
use std::path::PathBuf;

use etgold_models::Md3Model;
use glam::Vec3;

use super::*;

/// One primitive of the test GLB: an axis-aligned box in glTF space.
struct BoxPrim {
    min: [f32; 3],
    max: [f32; 3],
    material: usize,
}

/// Appends a box's 24 vertices (4 per face, outward normals, CCW) to the buffers.
fn push_box(
    b: &BoxPrim,
    pos: &mut Vec<[f32; 3]>,
    nrm: &mut Vec<[f32; 3]>,
    uv: &mut Vec<[f32; 2]>,
    idx: &mut Vec<u16>,
) {
    for axis in 0..3 {
        for sign in [-1.0f32, 1.0] {
            let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
            let mut n = [0.0; 3];
            n[axis] = sign;
            let first = pos.len() as u16;
            for (cu, cv) in [(0, 0), (1, 0), (1, 1), (0, 1)] {
                let mut p = [0.0; 3];
                p[axis] = if sign > 0.0 { b.max[axis] } else { b.min[axis] };
                p[u] = if cu == 1 { b.max[u] } else { b.min[u] };
                p[v] = if cv == 1 { b.max[v] } else { b.min[v] };
                pos.push(p);
                nrm.push(n);
                uv.push([cu as f32, cv as f32]);
            }
            // (u, v, n) is right-handed, so 0-1-2 is CCW seen from +n; flip for -n.
            if sign > 0.0 {
                idx.extend([first, first + 1, first + 2, first, first + 2, first + 3]);
            } else {
                idx.extend([first, first + 2, first + 1, first, first + 3, first + 2]);
            }
        }
    }
}

/// Builds a `.glb` with one node per box (each its own mesh/material), a `tag_top` node and a
/// 3x5 PNG texture on material 0 (material 1 is untextured, double-sided and alpha-masked).
fn test_glb(boxes: &[BoxPrim]) -> Vec<u8> {
    let mut png = Vec::new();
    image::RgbaImage::from_pixel(3, 5, image::Rgba([200, 30, 40, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("png");

    let mut bin: Vec<u8> = Vec::new();
    let mut views: Vec<(usize, usize)> = Vec::new();
    let mut push = |bytes: Vec<u8>| -> usize {
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        views.push((bin.len(), bytes.len()));
        bin.extend_from_slice(&bytes);
        views.len() - 1
    };
    let mut accessors = Vec::new();
    let mut meshes = Vec::new();
    let mut nodes = Vec::new();
    for (i, b) in boxes.iter().enumerate() {
        let (mut pos, mut nrm, mut uv, mut idx) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        push_box(b, &mut pos, &mut nrm, &mut uv, &mut idx);
        let count = pos.len();
        let vp = push(pos.iter().flatten().flat_map(|f| f.to_le_bytes()).collect());
        let vn = push(nrm.iter().flatten().flat_map(|f| f.to_le_bytes()).collect());
        let vt = push(uv.iter().flatten().flat_map(|f| f.to_le_bytes()).collect());
        let vi = push(idx.iter().flat_map(|f| f.to_le_bytes()).collect());
        let a = accessors.len();
        accessors.push(format!(
            r#"{{"bufferView":{vp},"componentType":5126,"count":{count},"type":"VEC3","min":{:?},"max":{:?}}}"#,
            b.min, b.max
        ));
        accessors.push(format!(
            r#"{{"bufferView":{vn},"componentType":5126,"count":{count},"type":"VEC3"}}"#
        ));
        accessors.push(format!(
            r#"{{"bufferView":{vt},"componentType":5126,"count":{count},"type":"VEC2"}}"#
        ));
        accessors.push(format!(
            r#"{{"bufferView":{vi},"componentType":5123,"count":{},"type":"SCALAR"}}"#,
            idx.len()
        ));
        meshes.push(format!(
            r#"{{"name":"mesh{i}","primitives":[{{"attributes":{{"POSITION":{},"NORMAL":{},"TEXCOORD_0":{}}},"indices":{},"material":{}}}]}}"#,
            a,
            a + 1,
            a + 2,
            a + 3,
            b.material
        ));
        nodes.push(format!(r#"{{"name":"box{i}","mesh":{i}}}"#));
    }
    let image_view = push(png);
    nodes.push(r#"{"name":"tag_top","translation":[0,1,0]}"#.to_owned());
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
    let scene_nodes: Vec<String> = (0..nodes.len()).map(|i| i.to_string()).collect();
    let view_json: Vec<String> = views
        .iter()
        .map(|(o, l)| format!(r#"{{"buffer":0,"byteOffset":{o},"byteLength":{l}}}"#))
        .collect();
    let json = format!(
        r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[{}]}}],"nodes":[{}],"meshes":[{}],
"materials":[{{"name":"Wrapping Paper","pbrMetallicRoughness":{{"baseColorTexture":{{"index":0}}}}}},
{{"name":"Ribbon","doubleSided":true,"alphaMode":"MASK","pbrMetallicRoughness":{{"baseColorFactor":[1,0.8,0,1]}}}}],
"textures":[{{"source":0}}],"images":[{{"bufferView":{image_view},"mimeType":"image/png"}}],
"accessors":[{}],"bufferViews":[{}],"buffers":[{{"byteLength":{}}}]}}"#,
        scene_nodes.join(","),
        nodes.join(","),
        meshes.join(","),
        accessors.join(","),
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

/// A fresh, empty scratch directory (removed on drop).
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("etgold-modkit-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch dir");
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, bytes).expect("write");
}

fn read_pk3(path: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut archive = zip::ZipArchive::new(fs::File::open(path).expect("open")).expect("zip");
    let mut out = BTreeMap::new();
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).expect("entry");
        assert_eq!(file.compression(), CompressionMethod::Deflated);
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).expect("read");
        out.insert(file.name().expect("utf-8 name").into_owned(), bytes);
    }
    out
}

const MANIFEST: &str = r#"
[pack]
name = "zz_test_pack"
version = 3

[[model]]
src = "src/models/gift.glb"
out = "models/multiplayer/medpack/medpack.md3"
shader_prefix = "models/test_pack/gift"
fit_width = 26.0
face = "+Z"
offset = [0.0, 0.0, 1.0]
"#;

fn make_pack(dir: &Path) {
    // Body: 2 x 1 x 1 glTF units (X wide, Z deep), base on the ground; lid on top.
    let glb = test_glb(&[
        BoxPrim {
            min: [-1.0, 0.0, -0.5],
            max: [1.0, 1.0, 0.5],
            material: 0,
        },
        BoxPrim {
            min: [-0.25, 1.0, -0.25],
            max: [0.25, 1.25, 0.25],
            material: 1,
        },
    ]);
    write(&dir.join("pack.toml"), MANIFEST.as_bytes());
    write(&dir.join("src/models/gift.glb"), &glb);
    write(
        &dir.join("src/models/players/temperate/body.skin"),
        b"md3_body,x\n",
    );
    write(&dir.join("src/scripts/test.etgfx"), b"// effect\n");
    write(&dir.join("src/.hidden"), b"skip me");
    write(&dir.join("CREDITS.md"), b"# Credits\n");
}

#[test]
fn builds_a_pack_end_to_end() {
    let scratch = Scratch::new("e2e");
    let pack_dir = scratch.0.join("pack");
    make_pack(&pack_dir);
    let out = scratch.0.join("dist");
    let report = build_pack(&pack_dir, &out).expect("build");
    assert_eq!(report.pk3, out.join("zz_test_pack_v3.pk3"));

    let files = read_pk3(&report.pk3);
    let names: Vec<&str> = files.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "CREDITS.md",
            "models/multiplayer/medpack/medpack.md3",
            "models/players/temperate/body.skin",
            "models/test_pack/gift_ribbon.tga",
            "models/test_pack/gift_wrapping_paper.tga",
            "scripts/test.etgfx",
            "scripts/zz_test_pack.shader",
        ]
    );
    assert_eq!(files["scripts/test.etgfx"], b"// effect\n");

    let md3 = Md3Model::from_bytes(&files["models/multiplayer/medpack/medpack.md3"]).expect("md3");
    let surface_names: Vec<&str> = md3.surfaces.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(surface_names, ["wrapping_paper", "ribbon"]);
    assert_eq!(
        md3.surfaces[0].default_shader(),
        Some("models/test_pack/gift_wrapping_paper")
    );
    assert_eq!(md3.tag_names, ["tag_top"]);

    // glTF X (width 2) faces sideways after `face = "+Z"`: the widest horizontal extent (2
    // units) is fitted to 26, so the scale is 13; height 1.25 * 13, raised by the offset.
    let frame = &md3.frames[0];
    assert!(
        (frame.maxs.z - (1.25 * 13.0 + 1.0)).abs() < 0.02,
        "{:?}",
        frame.maxs
    );
    assert!((frame.mins.z - 1.0).abs() < 0.02);
    assert!(
        (frame.maxs.y - frame.mins.y - 26.0).abs() < 0.02,
        "{frame:?}"
    );
    assert!(
        (frame.maxs.x - frame.mins.x - 13.0).abs() < 0.02,
        "{frame:?}"
    );
    // Tag at glTF (0, 1, 0) -> id Tech 3 (0, 0, 13 + 1).
    assert!((md3.tag_poses[0].origin - Vec3::new(0.0, 0.0, 14.0)).length() < 1e-4);

    // Clockwise winding: the top face of the body (normal +Z) is clockwise seen from above.
    let body = &md3.surfaces[0];
    let verts = body.frame_vertices(0).expect("frame");
    let top = body
        .triangles
        .iter()
        .find(|t| t.iter().all(|&i| verts[i as usize].normal().z > 0.9))
        .expect("top face");
    let [a, b, c] = top.map(|i| verts[i as usize].position());
    assert!(
        (b - a).cross(c - a).z < 0.0,
        "MD3 triangles must be clockwise"
    );

    // Textures: power-of-two TGA (3x5 PNG -> 4x4), solid colour for the untextured material.
    for name in [
        "models/test_pack/gift_wrapping_paper.tga",
        "models/test_pack/gift_ribbon.tga",
    ] {
        let img = image::load_from_memory_with_format(&files[name], image::ImageFormat::Tga)
            .expect("tga");
        assert!(img.width().is_power_of_two() && img.height().is_power_of_two());
    }

    let shader = String::from_utf8(files["scripts/zz_test_pack.shader"].clone()).expect("utf8");
    assert!(shader.contains("models/test_pack/gift_wrapping_paper\n{"));
    assert!(shader.contains("map models/test_pack/gift_ribbon.tga"));
    assert!(shader.contains("cull disable"));
    assert!(shader.contains("alphaFunc GE128"));

    // Deterministic output.
    let first = fs::read(&report.pk3).expect("pk3");
    build_pack(&pack_dir, &out).expect("rebuild");
    assert_eq!(fs::read(&report.pk3).expect("pk3"), first);
}

#[test]
fn rejects_collisions_and_limit_violations() {
    let scratch = Scratch::new("errors");
    let pack_dir = scratch.0.join("pack");
    make_pack(&pack_dir);
    // A verbatim file that clashes (case-insensitively) with a generated one.
    write(&pack_dir.join("src/Models/Test_Pack/Gift_Ribbon.TGA"), b"x");
    let err = build_pack(&pack_dir, &scratch.0.join("dist")).expect_err("collision");
    assert!(err.to_string().contains("case-insensitive"), "{err}");
    fs::remove_dir_all(pack_dir.join("src/Models/Test_Pack")).expect("rm");
    let _ = fs::remove_dir(pack_dir.join("src/Models"));

    // A model far larger than the MD3 coordinate range.
    let manifest = MANIFEST.replace("fit_width = 26.0", "fit_width = 4000.0");
    write(&pack_dir.join("pack.toml"), manifest.as_bytes());
    let err = build_pack(&pack_dir, &scratch.0.join("dist")).expect_err("range");
    assert!(err.to_string().contains("MD3 range"), "{err}");
    assert!(!scratch.0.join("dist/zz_test_pack_v3.pk3").exists());
}

#[test]
fn one_source_can_stand_in_for_several_stock_models() {
    let scratch = Scratch::new("shared");
    let pack_dir = scratch.0.join("pack");
    make_pack(&pack_dir);
    let manifest = format!(
        "{MANIFEST}\n[[model]]\nsrc = \"src/models/gift.glb\"\n\
         out = \"models/multiplayer/medpack/medpack_pickup.md3\"\n\
         shader_prefix = \"models/test_pack/gift\"\nfit_width = 40.0\n"
    );
    write(&pack_dir.join("pack.toml"), manifest.as_bytes());
    let report = build_pack(&pack_dir, &scratch.0.join("dist")).expect("shared build");
    let files = read_pk3(&report.pk3);
    assert!(files.contains_key("models/multiplayer/medpack/medpack_pickup.md3"));
    // Textures and shaders of the reused source are stored once.
    let textures = files.keys().filter(|k| k.ends_with(".tga")).count();
    assert_eq!(textures, 2);
    let script = String::from_utf8_lossy(&files["scripts/zz_test_pack.shader"]).into_owned();
    assert_eq!(
        script.matches("models/test_pack/gift_ribbon\n").count(),
        1,
        "{script}"
    );
}

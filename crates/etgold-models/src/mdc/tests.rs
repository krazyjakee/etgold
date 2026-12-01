use super::*;

fn i32s(buf: &mut Vec<u8>, vals: &[i32]) {
    for v in vals {
        buf.extend_from_slice(&v.to_le_bytes());
    }
}
fn i16s(buf: &mut Vec<u8>, vals: &[i16]) {
    for v in vals {
        buf.extend_from_slice(&v.to_le_bytes());
    }
}
fn f32s(buf: &mut Vec<u8>, vals: &[f32]) {
    for v in vals {
        buf.extend_from_slice(&v.to_le_bytes());
    }
}
fn fixed(buf: &mut Vec<u8>, s: &str, len: usize) {
    let mut raw = vec![0u8; len];
    raw[..s.len()].copy_from_slice(s.as_bytes());
    buf.extend_from_slice(&raw);
}

fn pack(dx: i32, dy: i32, dz: i32, normal: u32) -> u32 {
    ((127 + dx) as u32)
        | (((127 + dy) as u32) << 8)
        | (((127 + dz) as u32) << 16)
        | (normal << 24)
}

/// 3 frames: frame 0 = base 0, frame 1 = base 0 + compressed 0, frame 2 = base 1.
fn build_mdc(base_frame_for_frame2: i16) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(MDC_MAGIC);
    i32s(&mut b, &[MDC_VERSION]);
    fixed(&mut b, "models/test.mdc", MAX_QPATH);
    // flags, numFrames, numTags, numSurfaces, numSkins
    i32s(&mut b, &[0, 3, 1, 1, 0]);
    // ofsFrames, ofsTagNames, ofsTags, ofsSurfaces, ofsEnd
    i32s(&mut b, &[112, 280, 344, 380, 680]);
    assert_eq!(b.len(), 112);
    for f in 0..3 {
        f32s(
            &mut b,
            &[-8.0, -8.0, 0.0, 8.0, 8.0, 16.0, 0.0, 0.0, 0.0, 12.0],
        );
        fixed(&mut b, &format!("frame{f}"), 16);
    }
    fixed(&mut b, "tag_a", MAX_QPATH);
    // tags: xyz (1/64), angles (MDC_TAG_ANGLE_SCALE)
    let yaw90 = (90.0 / MDC_TAG_ANGLE_SCALE).round() as i16;
    for f in 0..3i16 {
        i16s(&mut b, &[64 * f, 0, 128, 0, yaw90, 0]);
    }
    assert_eq!(b.len(), 380);
    // surface header
    b.extend_from_slice(MDC_MAGIC);
    fixed(&mut b, "Body_1", MAX_QPATH);
    // flags, numComp, numBase, numShaders, numVerts, numTris
    i32s(&mut b, &[0, 1, 2, 1, 3, 1]);
    // ofsTri, ofsShaders, ofsSt, ofsXyz, ofsComp, ofsBase, ofsCompF, ofsEnd
    i32s(&mut b, &[124, 136, 204, 228, 276, 288, 294, 300]);
    i32s(&mut b, &[0, 1, 2]);
    fixed(&mut b, "textures/test/body", MAX_QPATH);
    i32s(&mut b, &[0]);
    f32s(&mut b, &[0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
    // base frame 0 and 1: xyz (1/64) + lat/long normal
    for base in 0..2i16 {
        for v in 0..3i16 {
            i16s(&mut b, &[64 * v + base * 640, 32 * v, -16 * v, 0]);
        }
    }
    for (v, n) in [(0, 0u32), (1, 5), (2, 255)] {
        let packed = pack(20 * (v + 1), -10, 0, n);
        b.extend_from_slice(&packed.to_le_bytes());
    }
    i16s(&mut b, &[0, 0, base_frame_for_frame2]);
    i16s(&mut b, &[-1, 0, -1]);
    assert_eq!(b.len(), 680);
    b
}

#[test]
fn decodes_compressed_offsets_like_the_reference_macro() {
    let (ofs, n) = decode_mdc_offset(pack(20, -10, 0, 5));
    assert!((ofs - Vec3::new(1.0, -0.5, 0.0)).length() < 1e-6);
    assert_eq!(n.to_array(), MDC_ANORMALS[5]);
    let (ofs, _) = decode_mdc_offset(0);
    assert!((ofs - Vec3::splat(-127.0 * 0.05)).length() < 1e-5);
    assert!((ofs.x + 6.35).abs() < 1e-5);
}

#[test]
fn parses_mdc_and_decodes_frames() {
    let model = MdcModel::from_bytes(&build_mdc(1)).expect("parse mdc");
    assert_eq!(model.num_frames(), 3);
    let s = &model.surfaces[0];
    assert_eq!(s.name, "body");
    assert_eq!(s.frame_comp_frames, vec![None, Some(0), None]);
    // frame 0: base 0 exactly
    let (p, n) = s.decode_vertex(0, 1).unwrap();
    assert!((p - Vec3::new(1.0, 0.5, -0.25)).length() < 1e-6);
    assert!((n - Vec3::Z).length() < 1e-6);
    // frame 1: base 0 + compressed offset (2.0, -0.5, 0) with an anorm normal
    let (p, n) = s.decode_vertex(1, 1).unwrap();
    assert!((p - Vec3::new(3.0, 0.0, -0.25)).length() < 1e-6);
    assert_eq!(n.to_array(), MDC_ANORMALS[5]);
    // frame 2: base 1
    let (p, _) = s.decode_vertex(2, 0).unwrap();
    assert!((p - Vec3::new(10.0, 0.0, 0.0)).length() < 1e-6);
    // tags
    let tag = model.tag("TAG_A", 2).unwrap();
    assert!((tag.origin - Vec3::new(2.0, 0.0, 2.0)).length() < 1e-6);
    assert!((tag.axis.x_axis - Vec3::Y).length() < 1e-3);
    // evaluation halfway between frame 0 and frame 1
    let mesh = model.evaluate_surface(0, 0, 1, 0.5).unwrap();
    assert!((mesh.positions[1] - Vec3::new(2.0, 0.25, -0.25)).length() < 1e-6);
    assert_eq!(mesh.indices, vec![0, 1, 2]);
}

#[test]
fn md3_conversion_matches_reference_decode_within_a_64th() {
    let bytes = build_mdc(1);
    let model = MdcModel::from_bytes(&bytes).unwrap();
    let md3 = model.to_md3();
    assert_eq!(md3.frames.len(), 3);
    assert_eq!(md3.num_tags, 1);
    assert_eq!(md3.surfaces[0].num_frames, 3);
    for frame in 0..3 {
        let reference = model.surfaces[0].decode_frame(frame).unwrap();
        let verts = md3.surfaces[0].frame_vertices(frame).unwrap();
        for ((p, n), v) in reference.iter().zip(verts) {
            assert!((v.position() - *p).abs().max_element() <= 1.0 / 128.0 + 1e-6);
            assert!(v.normal().dot(*n) > 0.99);
        }
    }
    let tag = md3.interpolate_tag("tag_a", 1, 1, 0.0).unwrap();
    assert!((tag.origin - Vec3::new(1.0, 0.0, 2.0)).length() < 1e-6);
    // magic dispatch through the shared .md3 entry point
    let via_any = Md3Model::from_bytes_any(&bytes).unwrap();
    assert_eq!(via_any, md3);
}

#[test]
fn rejects_malformed_mdc() {
    let bytes = build_mdc(1);
    assert!(MdcModel::from_bytes(&bytes[..200]).is_err());
    assert!(MdcModel::from_bytes(&build_mdc(7)).is_err());
    let mut wrong = bytes.clone();
    wrong[4] = 3;
    assert!(matches!(
        MdcModel::from_bytes(&wrong),
        Err(ModelError::UnsupportedVersion { .. })
    ));
    let mut bad_magic = bytes.clone();
    bad_magic[..4].copy_from_slice(b"IDP3");
    assert!(matches!(
        MdcModel::from_bytes(&bad_magic),
        Err(ModelError::InvalidMagic { .. })
    ));
}

#[test]
fn rejects_forged_surface_count_and_excessive_md3_expansion() {
    // Forged num_surfaces = i32::MAX must fail before allocating.
    let mut forged = build_mdc(1);
    // Header offset 84 = num_surfaces (ident 4 + ver 4 + name 64 + flags 4 + frames 4 + tags 4)
    forged[84..88].copy_from_slice(&i32::MAX.to_le_bytes());
    assert!(MdcModel::from_bytes(&forged).is_err());

    // Expanding a surface past MAX_EXPANDED_MDC_VERTS returns Err instead of OOMing.
    let mut model = MdcModel::from_bytes(&build_mdc(1)).unwrap();
    let surf = &mut model.surfaces[0];
    surf.num_verts = 5_000;
    // 500 * 5_000 = 2_500_000 > MAX_EXPANDED_MDC_VERTS
    surf.frame_base_frames = vec![0u16; 500];
    surf.frame_comp_frames = vec![None; 500];
    assert!(matches!(
        model.try_to_md3(),
        Err(ModelError::InvalidCount { .. })
    ));
    assert!(model.to_md3().surfaces.is_empty());
}

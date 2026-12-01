use super::budget::*;
use super::spawn::*;
use super::*;
use crate::render::gamemodels::ModelLodSettings;
use crate::render::lighting::LightgridLit;
use crate::render::material::{
    Q3_FLAG_BAKED_LIGHT, Q3_FLAG_ET_GAMMA_LIGHT, Q3_FLAG_FULLBRIGHT, Q3_FLAG_VERTEX_LIGHT,
    Q3_META_ALLOW_POM, Q3_META_IS_DYNAMIC_MODEL, Q3EnhancedMaterial,
};
use crate::render::models::{ModelMaterial, Q3ModelAssetCtx};
use etgold_models::project_radius;

#[test]
fn anim_state_copies_entity_fields() {
    let mut s = CharacterAnimState::new("characters/temperate/axis/soldier.char", 3);
    s.set_entity_state(
        87 | etgold_models::ANIM_TOGGLEBIT,
        175,
        glam::Vec3::new(5.0, 90.0, 0.0),
        45.0,
        EF_CROUCHING,
        34,
        glam::Vec3::new(10.0, 0.0, 0.0),
    );
    assert_eq!(s.legs_anim & !etgold_models::ANIM_TOGGLEBIT, 87);
    assert_eq!(s.torso_anim, 175);
    assert_eq!(s.weapon, 34);
    assert_eq!(s.legs.animation, None);
}

#[test]
fn legacy_lean_bits_ease_in_and_out_like_cg_predict_lean() {
    let mut s = CharacterAnimState::new("characters/temperate/axis/soldier.char", 3);
    s.set_presentation(1, false, LeanInput::Flags(STAT_LEAN_RIGHT));
    s.update_lean(0.0);
    // `LEAN_TIME_TO`: full lean (28 units) after 200 ms.
    assert!((s.update_lean(100.0) - 14.0).abs() < 0.2, "{}", s.lean);
    assert!((s.update_lean(200.0) - LEAN_MAX).abs() < 1e-3);
    // Firing cancels the lean, easing back over `LEAN_TIME_FR`.
    s.e_flags = EF_FIRING;
    s.update_lean(0.0);
    assert!((s.update_lean(150.0) - 14.0).abs() < 0.2, "{}", s.lean);
    // The local body uses the predicted `leanf`; vanilla remote players have none.
    s.set_presentation(1, false, LeanInput::Offset(-9.0));
    s.e_flags = 0;
    assert!((s.update_lean(200.0) + 9.0).abs() < 1e-6);
    s.set_presentation(1, false, LeanInput::None);
    assert_eq!(s.update_lean(100.0), 0.0);
}

#[test]
fn travel_lean_pitches_forward_and_rolls_into_strafes() {
    assert_eq!(travel_lean(glam::Vec3::ZERO, 0.0), (0.0, 0.0));
    // Running forward along legs yaw 0 (+X): `legsAngles[PITCH] += 0.05 * speed`.
    let (pitch, roll) = travel_lean(glam::Vec3::new(320.0, 0.0, 0.0), 0.0);
    assert!((pitch - 16.0).abs() < 1e-3 && roll.abs() < 1e-3);
    // Strafing left (+Y): `legsAngles[ROLL] -= 0.05 * speed`.
    let (pitch, roll) = travel_lean(glam::Vec3::new(0.0, 200.0, 0.0), 0.0);
    assert!(pitch.abs() < 1e-3 && (roll + 10.0).abs() < 1e-3);
}

#[test]
fn missing_characters_are_cached_as_failures() {
    let root = std::env::temp_dir().join("etgold_client_empty_vfs");
    std::fs::create_dir_all(root.join("etmain")).unwrap();
    let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain")).unwrap();
    let mut cache = CharacterCache::default();
    assert!(cache.get_or_load(&vfs, "characters/none.char").is_none());
    assert!(cache.characters.contains_key("characters/none.char"));
}

/// A one-surface `.mdm` with `num_verts` vertices and `min_lod`, for LOD budget tests.
fn lod_test_mesh(num_verts: usize, min_lod: usize) -> MdmModel {
    let vertex = etgold_models::MdmVertex {
        normal: glam::Vec3::Z,
        uv: [0.0, 0.0],
        first_weight: 0,
        num_weights: 0,
    };
    MdmModel {
        name: "test.mdm".to_owned(),
        lod_scale: 1.0,
        lod_bias: 0.0,
        surfaces: vec![etgold_models::MdmSurface {
            name: "body".to_owned(),
            shader: String::new(),
            shader_index: 0,
            min_lod,
            vertices: vec![vertex; num_verts],
            weights: Vec::new(),
            triangles: Vec::new(),
            collapse_map: Vec::new(),
            bone_references: Vec::new(),
            max_bone_index: None,
        }],
        tags: Vec::new(),
    }
}

/// Lerp frames of a looping 20 fps animation at `t_ms` (`backlerp` 1 -> 0 every 50 ms).
fn lerp_at(t_ms: i32) -> LerpFrame {
    let frame = t_ms / 50;
    LerpFrame {
        frame,
        old_frame: frame - 1,
        backlerp: 1.0 - (t_ms % 50) as f32 / 50.0,
        ..LerpFrame::default()
    }
}

#[test]
fn pose_key_bounds_per_frame_reskins_across_32_characters() {
    const CHARACTERS: usize = 32;
    const FRAMES: u32 = 288; // 2 s at 144 Hz.
    let mesh = lod_test_mesh(1000, 200);
    let lod = ModelLodSettings::default();
    // 8 close-up, 8 mid-distance and 8 distant characters in view, 8 only in a shadow cascade.
    let views: Vec<RigView> = (0..CHARACTERS)
        .map(|i| match i / 8 {
            0 => RigView::from_projection(true, 0.2, &mesh, &lod),
            1 => RigView::from_projection(true, 0.06, &mesh, &lod),
            2 => RigView::from_projection(true, 0.01, &mesh, &lod),
            _ => RigView::from_projection(false, 0.2, &mesh, &lod),
        })
        .collect();
    let mut last_keys = [None; CHARACTERS];
    let mut last_exact = [None; CHARACTERS];
    let mut reskins = [0u32; CHARACTERS];
    let mut exact_reskins = 0u32;
    for frame in 0..FRAMES {
        for (i, view) in views.iter().enumerate() {
            // Staggered animation phase per character.
            let t_ms = (frame * 1000 / 144) as i32 + i as i32 * 7;
            let lerp = lerp_at(t_ms);
            let key = character_pose_key(&lerp, &lerp, glam::Vec3::ZERO, *view);
            if last_keys[i] != Some(key) {
                last_keys[i] = Some(key);
                reskins[i] += 1;
            }
            let exact = (lerp.frame, lerp.backlerp.to_bits());
            if last_exact[i] != Some(exact) {
                last_exact[i] = Some(exact);
                exact_reskins += 1;
            }
        }
    }
    // An unquantized `backlerp` key re-skins and re-uploads every character every frame.
    assert!(exact_reskins >= 31 * FRAMES, "{exact_reskins}");
    // Visible main-view characters animate smoothly across 144 Hz displays (near 320 Hz,
    // mid 240 Hz, far 160 Hz at 20 fps anim)...
    for &n in &reskins[..24] {
        assert!(n >= FRAMES * 5 / 6, "visible main-view: {n}");
    }
    // ...while off-screen shadow-cascade-only rigs stay bounded at ~80 Hz (4 substeps x 20 fps
    // = ~160 updates in 288 frames).
    for &n in &reskins[24..] {
        assert!(
            (FRAMES / 2..=FRAMES * 2 / 3).contains(&n),
            "shadow-only: {n}"
        );
    }
}

#[test]
fn continuous_lod_and_update_rate_follow_projected_radius() {
    let mesh = lod_test_mesh(1000, 200);
    let surface = &mesh.surfaces[0];
    let lod = ModelLodSettings::default();
    let mut prev_verts = usize::MAX;
    let mut prev_steps = u16::MAX;
    for dist in [64.0, 256.0, 512.0, 1024.0, 2048.0, 4096.0, 8192.0] {
        let pr = project_radius(36.0, dist, 1.7);
        let view = RigView::from_projection(true, pr, &mesh, &lod);
        let verts = surface.lod_vertex_count(f32::from(view.lod_q()) / LOD_FRACTION_STEPS);
        let steps = view.backlerp_steps();
        assert!((200..=1000).contains(&verts), "{dist}: {verts}");
        assert!(verts <= prev_verts, "LOD must not increase with distance");
        assert!(
            steps <= prev_steps,
            "update rate must not increase with distance"
        );
        prev_verts = verts;
        prev_steps = steps;
    }
    let pr = project_radius(36.0, 64.0, 1.7);
    let near = RigView::from_projection(true, pr, &mesh, &lod);
    assert_eq!(near.lod_q(), 32);
    assert_eq!(near.backlerp_steps(), FULL_RATE_BACKLERP_STEPS);
    // Distant characters bottom out at the surface's `min_lod` and the lowest visible rate.
    assert_eq!(prev_verts, 200);
    assert_eq!(prev_steps, LOW_RATE_BACKLERP_STEPS);
    // Near-plane intersection (projected radius 0) and no camera are full detail.
    assert_eq!(RigView::from_projection(true, 0.0, &mesh, &lod).lod_q(), 32);
    assert_eq!(RigView::FULL.lod_q(), 32);
    assert_eq!(RigView::FULL.backlerp_steps(), FULL_RATE_BACKLERP_STEPS);
    // Shadow-cascade-only rigs keep updating, at the shadow-only rate.
    let shadow = RigView::from_projection(false, 0.5, &mesh, &lod);
    assert_eq!(shadow.backlerp_steps(), SHADOW_ONLY_BACKLERP_STEPS);
    // `r_lodbias` lowers detail.
    let mut biased = lod;
    biased.lod_bias = 2;
    let unbiased_lod = RigView::from_projection(true, 0.1, &mesh, &lod).lod_fraction;
    let biased_lod = RigView::from_projection(true, 0.1, &mesh, &biased).lod_fraction;
    assert!(biased_lod < unbiased_lod);
}

#[test]
fn pose_key_skips_unchanged_and_sub_step_poses() {
    let mesh = lod_test_mesh(100, 50);
    let lod = ModelLodSettings::default();
    let near = RigView::FULL;
    let far = RigView::from_projection(true, 0.01, &mesh, &lod);
    let shadow = RigView {
        in_main_view: false,
        ..near
    };
    let zero = glam::Vec3::ZERO;
    let a = lerp_at(1008);
    let sub = lerp_at(1009);
    let b = lerp_at(1011);
    // Paused / unchanged inputs never re-skin.
    let first = character_pose_key(&a, &a, zero, near);
    let again = character_pose_key(&a, &a, zero, near);
    assert_eq!(first, again);
    // Static held frames (`old_frame == frame`) ignore `backlerp` changes completely.
    let held_a = LerpFrame {
        frame: 5,
        old_frame: 5,
        backlerp: 0.9,
        ..LerpFrame::default()
    };
    let held_b = LerpFrame {
        frame: 5,
        old_frame: 5,
        backlerp: 0.1,
        ..LerpFrame::default()
    };
    assert_eq!(
        character_pose_key_with_smooth(&held_a, &held_a, zero, near, true),
        character_pose_key_with_smooth(&held_b, &held_b, zero, near, true)
    );
    // 1 ms sub-step stays inside the 320 Hz full-rate bucket; crossing a 3.125 ms bucket
    // boundary re-skins a close-up rig but not a distant one.
    assert_eq!(
        character_pose_key(&a, &a, zero, near),
        character_pose_key(&sub, &sub, zero, near)
    );
    assert_ne!(
        character_pose_key(&a, &a, zero, near),
        character_pose_key(&b, &b, zero, near)
    );
    assert_eq!(
        character_pose_key(&a, &a, zero, far),
        character_pose_key(&b, &b, zero, far)
    );
    // Sub-quantum aim jitter is ignored; half a degree matters for visible rigs but not
    // shadow-only rigs (1 degree shadow quantization).
    let jitter = glam::Vec3::new(0.01, 0.01, 0.0);
    assert_eq!(
        character_pose_key(&a, &a, zero, near),
        character_pose_key(&a, &a, jitter, near)
    );
    let half_degree = glam::Vec3::new(0.5, 0.0, 0.0);
    assert_ne!(
        character_pose_key(&a, &a, zero, near),
        character_pose_key(&a, &a, half_degree, near)
    );
    assert_eq!(
        character_pose_key(&a, &a, zero, shadow),
        character_pose_key(&a, &a, half_degree, shadow)
    );
    // Entering the main view from a shadow-only state re-skins immediately.
    assert_ne!(
        character_pose_key(&a, &a, zero, shadow),
        character_pose_key(&a, &a, zero, near)
    );
    // `backlerp` buckets stay in `0..steps`, including the exact frame start (1.0).
    assert_eq!(quantize_backlerp(1.0, 2), 1);
    assert_eq!(quantize_backlerp(0.0, 2), 0);
    assert_eq!(quantize_backlerp(f32::NAN, 4), 0);
}

#[test]
fn rank_badge_shader_maps_non_private_ranks() {
    assert_eq!(rank_badge_shader(0), None);
    assert_eq!(rank_badge_shader(1).as_deref(), Some("gfx/hud/ranks/rank2"));
    assert_eq!(
        rank_badge_shader(10).as_deref(),
        Some("gfx/hud/ranks/rank11")
    );
    assert_eq!(rank_badge_shader(11), None);
}

#[test]
fn character_surface_materials_are_lit_and_carry_lightgrid_templates() {
    use bevy::ecs::world::CommandQueue;
    use etgold_shader::ShaderLibrary;

    use super::super::TextureCache;
    use super::super::lighting::LightgridTemplate;
    use super::super::material::Q3MaterialAnimations;
    use super::super::presets::RenderSettings;

    let mut lib = ShaderLibrary::new();
    lib.add_script(
        r"
        models/players/temperate/axis/soldier/body
        {
            cull none
            {
                map models/players/temperate/axis/soldier/body.tga
                alphaFunc GE128
                depthWrite
            }
        }
        gfx/hud/ranks/rank3
        {
            nopicmip
            nomipmaps
            {
                map gfx/hud/ranks/rank3.tga
                blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
            }
        }
        models/players/glow_fx
        {
            {
                map models/players/glow_fx.tga
                blendFunc GL_ONE GL_ONE
            }
        }
        ",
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

    // Omitted-rgbGen body shader, blend rank badge, and bare texture must all be lit &
    // lightgrid-eligible (`Q3_META_IS_DYNAMIC_MODEL`, `unlit: false`, no fullbright flags).
    let body =
        character_surface_material(&mut ctx, "models/players/temperate/axis/soldier/body")
            .expect("body material");
    let rank =
        character_surface_material(&mut ctx, "gfx/hud/ranks/rank3").expect("rank material");
    let bare =
        character_surface_material(&mut ctx, "models/players/temperate/allied/helmet.tga")
            .expect("bare material");
    let additive =
        character_surface_material(&mut ctx, "models/players/glow_fx").expect("glow");

    for mat in [&body, &rank, &bare] {
        assert!(
            mat.receives_lightgrid(ctx.materials, ctx.q3_materials),
            "character surface must receive lightgrid: {mat:?}"
        );
        let ModelMaterial::Enhanced(h) = mat else {
            panic!("expected Q3EnhancedMaterial");
        };
        let asset = ctx.q3_materials.get(h).expect("q3 asset");
        assert!(!asset.base.unlit);
        assert_eq!(
            asset.extension.params.flags
                & (Q3_FLAG_FULLBRIGHT
                    | Q3_FLAG_VERTEX_LIGHT
                    | Q3_FLAG_BAKED_LIGHT
                    | Q3_FLAG_ET_GAMMA_LIGHT),
            0
        );
        assert_ne!(
            asset.extension.params.exp_info.z & Q3_META_IS_DYNAMIC_MODEL,
            0
        );
        assert_eq!(asset.extension.params.exp_info.z & Q3_META_ALLOW_POM, 0);
        assert!(asset.base.reflectance <= 0.35 + 1e-5);
    }
    assert!(
        !additive.receives_lightgrid(ctx.materials, ctx.q3_materials),
        "additive glow stays unlit"
    );

    // `spawn_attachment` tags lit head/accessory children with `LightgridTemplate`.
    let mesh = ctx.meshes.add(Cuboid::new(1.0, 1.0, 1.0));
    let mut world = World::new();
    let mut queue = CommandQueue::default();
    let mut commands = Commands::new(&mut queue, &world);
    let root = commands.spawn(LightgridLit::new()).id();
    let pivot = commands.spawn(ChildOf(root)).id();
    let mut out = Vec::new();
    spawn_attachment(
        &mut commands,
        pivot,
        vec![(mesh.clone(), rank), (mesh, additive)],
        AttachKind::HeadAccessory,
        false,
        true,
        &ctx,
        &mut out,
    );
    queue.apply(&mut world);

    assert_eq!(out.len(), 1);
    let mut templates = world.query::<&LightgridTemplate>();
    assert_eq!(templates.iter(&world).count(), 1);
}

#[test]
fn smooth_character_budget_caps_near_field_count_and_keeps_far_and_classic_quantized() {
    // 20 visible near rigs (within 1536u) + 4 distant rigs (> 1536u): only the 16 closest
    // near-field rigs are selected for continuous sub-frame skinning by default.
    let mut candidates: Vec<(usize, f32)> = (0..24)
        .map(|i| {
            let dist = if i < 20 {
                100.0 + (i as f32) * 50.0
            } else {
                SMOOTH_ANIM_MAX_DIST + 64.0 + (i as f32) * 100.0
            };
            (i, dist * dist)
        })
        .collect();
    // Reverse order to prove sorting picks the closest, not the first.
    candidates.reverse();
    let mut selected = Vec::new();
    select_smooth_near_field(
        &mut candidates,
        SMOOTH_ANIM_MAX_DIST,
        MAX_SMOOTH_ANIM_CHARACTERS,
        &mut selected,
    );
    assert_eq!(selected.len(), MAX_SMOOTH_ANIM_CHARACTERS);
    assert_eq!(
        selected,
        (0..MAX_SMOOTH_ANIM_CHARACTERS).collect::<Vec<_>>()
    );

    // Verify pose key behavior: smooth near-field distinguishes 240/360 Hz sub-frame deltas
    // (1 ms apart inside a 50 ms anim frame) while non-smooth rigs use LOD bucket cadence.
    let mesh = lod_test_mesh(100, 50);
    let lod = ModelLodSettings::default();
    let near = RigView::from_projection(true, 0.25, &mesh, &lod);
    let far = RigView::from_projection(true, 0.01, &mesh, &lod);
    let shadow_only = RigView::from_projection(false, 0.25, &mesh, &lod);
    let a = lerp_at(1010);
    let sub = lerp_at(1011);

    // Non-smooth (`smooth = false`): 1 ms step stays inside the same 320 Hz bucket.
    assert_eq!(
        character_pose_key_with_smooth(&a, &a, glam::Vec3::ZERO, near, false),
        character_pose_key_with_smooth(&sub, &sub, glam::Vec3::ZERO, near, false)
    );
    assert_eq!(
        character_pose_key_with_smooth(&a, &a, glam::Vec3::ZERO, near, false).backlerp_steps,
        FULL_RATE_BACKLERP_STEPS
    );
    // Smooth near-field (`smooth = true`, `in_main_view = true`): 1 ms step updates smoothly,
    // while identical paused poses still produce identical keys (zero redundant uploads).
    let smooth_a = character_pose_key_with_smooth(&a, &a, glam::Vec3::ZERO, near, true);
    let smooth_sub = character_pose_key_with_smooth(&sub, &sub, glam::Vec3::ZERO, near, true);
    assert_eq!(smooth_a.backlerp_steps, SMOOTH_BACKLERP_STEPS);
    assert_ne!(smooth_a, smooth_sub);
    assert_eq!(
        smooth_a,
        character_pose_key_with_smooth(&a, &a, glam::Vec3::ZERO, near, true)
    );
    // Off-screen shadow-only rig NEVER uses smooth steps even if passed `smooth = true`.
    assert_eq!(
        character_pose_key_with_smooth(&a, &a, glam::Vec3::ZERO, shadow_only, true)
            .backlerp_steps,
        SHADOW_ONLY_BACKLERP_STEPS
    );
    // Distant rig (outside smooth budget -> `smooth = false`) stays on low LOD cadence.
    assert_eq!(
        character_pose_key_with_smooth(&a, &a, glam::Vec3::ZERO, far, false).backlerp_steps,
        LOW_RATE_BACKLERP_STEPS
    );
}

#[test]
fn velocity_smoothing_dampens_snapshot_steps_and_resets_on_teleport() {
    let mut s = CharacterAnimState::new("characters/temperate/axis/soldier.char", 1);
    s.velocity = glam::Vec3::new(320.0, 0.0, 0.0);
    // First sample snaps immediately to initial velocity.
    assert_eq!(
        s.update_smoothed_velocity(7.0),
        glam::Vec3::new(320.0, 0.0, 0.0)
    );
    // A sudden 1-frame drop to zero eases smoothly instead of snapping upright.
    s.velocity = glam::Vec3::ZERO;
    let after_one_frame = s.update_smoothed_velocity(7.0);
    assert!(
        after_one_frame.x > 250.0 && after_one_frame.x < 300.0,
        "{after_one_frame:?}"
    );
    // Paused frames (`dt == 0`) hold smoothed velocity unchanged.
    assert_eq!(s.update_smoothed_velocity(0.0), after_one_frame);
    // Teleport reset snaps cleanly on the next update.
    s.reset_velocity_smoothing();
    assert_eq!(s.update_smoothed_velocity(7.0), glam::Vec3::ZERO);
}

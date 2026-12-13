use super::budget::*;
use super::spawn::*;
use super::*;
use crate::render::gamemodels::ModelLodSettings;
use crate::render::lighting::LightgridLit;
use crate::render::material::{
    Q3_FLAG_BAKED_LIGHT, Q3_FLAG_ET_GAMMA_LIGHT, Q3_FLAG_FULLBRIGHT, Q3_FLAG_VERTEX_LIGHT,
    Q3_META_ALLOW_POM, Q3_META_CHARACTER, Q3_META_IS_DYNAMIC_MODEL, Q3EnhancedMaterial,
};
use crate::render::models::{ModelMaterial, Q3ModelAssetCtx};
use etgold_cgame::bg_public::EF_CROUCHING;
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
    let mut last_cadence: [Option<SkinCadenceRecord>; CHARACTERS] = [None; CHARACTERS];
    let mut last_exact = [None; CHARACTERS];
    let mut reskins = [0u32; CHARACTERS];
    let mut exact_reskins = 0u32;
    let mut peak_steady_frame_reskins = 0u32;
    for frame in 0..FRAMES {
        let now_ms = f64::from(frame) * (1000.0 / 144.0);
        let mut frame_reskins = 0u32;
        for (i, view) in views.iter().enumerate() {
            // Staggered animation phase per character.
            let t_ms = now_ms.round() as i32 + i as i32 * 7;
            let lerp = lerp_at(t_ms);
            let tier = view.cadence_tier(false, CharacterAnimLod::Full);
            let key = character_pose_key(&lerp, &lerp, glam::Vec3::ZERO, *view);
            let slot = i as u32;
            let allowed = last_keys[i].is_none()
                || cadence_allows_reskin(last_cadence[i], now_ms, tier, slot, false);
            if last_keys[i] != Some(key) && allowed {
                last_keys[i] = Some(key);
                last_cadence[i] = Some(SkinCadenceRecord {
                    last_time_ms: now_ms,
                    last_bucket: staggered_cadence_bucket(now_ms, tier, slot),
                    tier,
                    dead: false,
                });
                reskins[i] += 1;
                frame_reskins += 1;
            }
            let exact = (lerp.frame, lerp.backlerp.to_bits());
            if last_exact[i] != Some(exact) {
                last_exact[i] = Some(exact);
                exact_reskins += 1;
            }
        }
        if frame > 0 {
            peak_steady_frame_reskins = peak_steady_frame_reskins.max(frame_reskins);
        }
    }
    // An unquantized `backlerp` key re-skins and re-uploads every character every frame.
    assert!(exact_reskins >= 31 * FRAMES, "{exact_reskins}");
    // Time-based cadences skip frames on a 144 Hz display: ~60 / 30 / 15 / 10 Hz across tiers
    // over 2 seconds (~125 / 60 / 30 / 20 reskins instead of 288).
    for &n in &reskins[..8] {
        assert!((100..=140).contains(&n), "full-rate (~60 Hz): {n}");
    }
    for &n in &reskins[8..16] {
        assert!((50..=70).contains(&n), "mid-rate (~30 Hz): {n}");
    }
    for &n in &reskins[16..24] {
        assert!((24..=36).contains(&n), "low-rate (~15 Hz): {n}");
    }
    for &n in &reskins[24..] {
        assert!((16..=24).contains(&n), "shadow-only (~10 Hz): {n}");
    }
    // Round-robin staggering prevents all 32 rigs from landing on the same frame.
    assert!(
        peak_steady_frame_reskins <= 14,
        "peak steady-state reskins per frame should stay staggered: {peak_steady_frame_reskins}"
    );
}

#[test]
fn continuous_lod_and_update_rate_follow_projected_radius() {
    let mesh = lod_test_mesh(1000, 200);
    let surface = &mesh.surfaces[0];
    let lod = ModelLodSettings::default();
    let mut prev_verts = usize::MAX;
    let mut prev_steps = u16::MAX;
    let mut prev_interval_ms = 0.0_f64;
    for dist in [64.0, 256.0, 512.0, 1024.0, 2048.0, 4096.0, 8192.0] {
        let pr = project_radius(36.0, dist, 1.7);
        let view = RigView::from_projection(true, pr, &mesh, &lod);
        let verts = surface.lod_vertex_count(f32::from(view.lod_q()) / LOD_FRACTION_STEPS);
        let steps = view.backlerp_steps();
        let interval_ms = view
            .cadence_tier(false, CharacterAnimLod::Full)
            .min_interval_ms();
        assert!((200..=1000).contains(&verts), "{dist}: {verts}");
        assert!(verts <= prev_verts, "LOD must not increase with distance");
        assert!(
            steps <= prev_steps,
            "update rate must not increase with distance"
        );
        assert!(
            interval_ms >= prev_interval_ms,
            "minimum re-skin interval must not decrease with distance"
        );
        prev_verts = verts;
        prev_steps = steps;
        prev_interval_ms = interval_ms;
    }
    let pr = project_radius(36.0, 64.0, 1.7);
    let near = RigView::from_projection(true, pr, &mesh, &lod);
    assert_eq!(near.lod_q(), 32);
    assert_eq!(near.backlerp_steps(), FULL_RATE_BACKLERP_STEPS);
    // Distant characters bottom out at the surface's `min_lod` and the lowest visible rate.
    assert_eq!(prev_verts, 200);
    assert_eq!(prev_steps, LOW_RATE_BACKLERP_STEPS);
    assert_eq!(prev_interval_ms, LOW_RATE_INTERVAL_MS);
    // Near-plane intersection (projected radius 0) and no camera are full detail.
    assert_eq!(RigView::from_projection(true, 0.0, &mesh, &lod).lod_q(), 32);
    assert_eq!(RigView::FULL.lod_q(), 32);
    assert_eq!(RigView::FULL.backlerp_steps(), FULL_RATE_BACKLERP_STEPS);
    // Shadow-cascade-only rigs keep updating, at the shadow-only rate.
    let shadow = RigView::from_projection(false, 0.5, &mesh, &lod);
    assert_eq!(shadow.backlerp_steps(), SHADOW_ONLY_BACKLERP_STEPS);
    assert_eq!(
        shadow
            .cadence_tier(false, CharacterAnimLod::Full)
            .min_interval_ms(),
        SHADOW_ONLY_INTERVAL_MS
    );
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
    let b = lerp_at(1015);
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
    // 1 ms sub-step stays inside the full-rate bucket; crossing a 12.5 ms bucket boundary
    // updates a close-up rig but not a distant one.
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
    // Sub-quantum aim jitter is ignored; half a degree matters for close non-smooth rigs (0.25°
    // quantization) but not shadow-only rigs (4° quantization).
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
    // Entering the main view from a shadow-only state re-skins immediately (even at far LOD).
    assert_ne!(
        character_pose_key(&a, &a, zero, shadow),
        character_pose_key(&a, &a, zero, near)
    );
    assert_ne!(
        character_pose_key(&a, &a, zero, shadow),
        character_pose_key(&a, &a, zero, far)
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
    let body = character_surface_material(&mut ctx, "models/players/temperate/axis/soldier/body")
        .expect("body material");
    let rank = character_surface_material(&mut ctx, "gfx/hud/ranks/rank3").expect("rank material");
    let bare = character_surface_material(&mut ctx, "models/players/temperate/allied/helmet.tga")
        .expect("bare material");
    let additive = character_surface_material(&mut ctx, "models/players/glow_fx").expect("glow");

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
        assert_ne!(asset.extension.params.exp_info.z & Q3_META_CHARACTER, 0);
        assert!(asset.base.reflectance <= 0.14 + 1e-5);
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
    select_nearest_entities(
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
        character_pose_key_with_smooth(&a, &a, glam::Vec3::ZERO, shadow_only, true).backlerp_steps,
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

#[test]
fn time_based_cadence_skips_within_tier_intervals_and_staggers_rigs() {
    // Within a tier's minimum interval, re-skins are skipped; crossing the staggered interval
    // boundary allows a re-skin, and promotions / alive->dead flips / clock rewinds bypass it.
    let tier = SkinCadenceTier::Low; // ~15 Hz (66.67 ms)
    assert!(cadence_allows_reskin(None, 0.0, tier, 0, false));
    let rec = SkinCadenceRecord {
        last_time_ms: 0.0,
        last_bucket: staggered_cadence_bucket(0.0, tier, 0),
        tier,
        dead: false,
    };
    assert!(!cadence_allows_reskin(Some(rec), 16.0, tier, 0, false));
    assert!(!cadence_allows_reskin(Some(rec), 50.0, tier, 0, false));
    let after_interval =
        cadence_allows_reskin(Some(rec), LOW_RATE_INTERVAL_MS + 1.0, tier, 0, false);
    assert!(after_interval);
    // Promotion to a faster tier (e.g. Low -> Full or ShadowOnly -> Mid) re-skins immediately.
    let promoted = cadence_allows_reskin(Some(rec), 10.0, SkinCadenceTier::Full, 0, false);
    assert!(promoted);
    // Alive -> dead transition bypasses cadence delay.
    assert!(cadence_allows_reskin(Some(rec), 10.0, tier, 0, true));
    // Backwards clock jump (demo seek / restart) re-skins immediately.
    let later = SkinCadenceRecord {
        last_time_ms: 500.0,
        last_bucket: staggered_cadence_bucket(500.0, tier, 0),
        tier,
        dead: false,
    };
    assert!(cadence_allows_reskin(Some(later), 100.0, tier, 0, false));

    // Round-robin staggering spreads 8 throttled (10 Hz) rigs evenly across 60 Hz frames instead
    // of spiking all 8 rigs on the same frame.
    let mut records: [Option<SkinCadenceRecord>; 8] = [None; 8];
    let mut max_per_frame = 0u32;
    let mut distinct_active_frames = 0u32;
    for frame in 0..60 {
        let now_ms = f64::from(frame) * (1000.0 / 60.0);
        let mut count = 0u32;
        for (slot, rec) in records.iter_mut().enumerate() {
            let slot_u32 = slot as u32;
            if cadence_allows_reskin(*rec, now_ms, SkinCadenceTier::Throttled, slot_u32, false) {
                *rec = Some(SkinCadenceRecord {
                    last_time_ms: now_ms,
                    last_bucket: staggered_cadence_bucket(
                        now_ms,
                        SkinCadenceTier::Throttled,
                        slot_u32,
                    ),
                    tier: SkinCadenceTier::Throttled,
                    dead: false,
                });
                count += 1;
            }
        }
        if frame > 0 {
            max_per_frame = max_per_frame.max(count);
            if count > 0 {
                distinct_active_frames += 1;
            }
        }
    }
    assert!(
        max_per_frame <= 2,
        "8 staggered 10 Hz rigs at 60 Hz should update at most 2/frame, got {max_per_frame}"
    );
    assert!(
        distinct_active_frames >= 30,
        "staggered updates should spread across many frames, got {distinct_active_frames}"
    );
}

#[test]
fn coarser_torso_and_leg_angle_quantization_for_distant_tiers() {
    let tiers = [
        SkinCadenceTier::Smooth,
        SkinCadenceTier::Full,
        SkinCadenceTier::Mid,
        SkinCadenceTier::Low,
        SkinCadenceTier::ShadowOnly,
        SkinCadenceTier::Throttled,
    ];
    for pair in tiers.windows(2) {
        assert!(
            pair[0].torso_angle_step_deg() <= pair[1].torso_angle_step_deg(),
            "torso quantization must not get finer at slower tier: {pair:?}"
        );
        assert!(
            pair[0].transform_angle_step_deg() <= pair[1].transform_angle_step_deg(),
            "legs/head quantization must not get finer at slower tier: {pair:?}"
        );
    }
    assert!(
        SkinCadenceTier::Smooth.torso_angle_step_deg()
            < SkinCadenceTier::Low.torso_angle_step_deg()
    );
    assert!(
        SkinCadenceTier::Smooth.transform_angle_step_deg()
            < SkinCadenceTier::Low.transform_angle_step_deg()
    );

    let frame = lerp_at(1000);
    let view = RigView::FULL;
    let zero = glam::Vec3::ZERO;
    let small_aim = glam::Vec3::new(0.1, 0.0, 0.0);
    // 0.1° torso aim change updates Smooth (0.0625°) but is ignored by Full (0.25°).
    assert_ne!(
        character_pose_key_for_tier(&frame, &frame, zero, view, SkinCadenceTier::Smooth),
        character_pose_key_for_tier(&frame, &frame, small_aim, view, SkinCadenceTier::Smooth)
    );
    assert_eq!(
        character_pose_key_for_tier(&frame, &frame, zero, view, SkinCadenceTier::Full),
        character_pose_key_for_tier(&frame, &frame, small_aim, view, SkinCadenceTier::Full)
    );
    // 0.8° torso aim change updates Mid (1° -> 1) but is ignored by Low (2° -> 0).
    let medium_aim = glam::Vec3::new(0.8, 0.0, 0.0);
    assert_ne!(
        character_pose_key_for_tier(&frame, &frame, zero, view, SkinCadenceTier::Mid),
        character_pose_key_for_tier(&frame, &frame, medium_aim, view, SkinCadenceTier::Mid)
    );
    assert_eq!(
        character_pose_key_for_tier(&frame, &frame, zero, view, SkinCadenceTier::Low),
        character_pose_key_for_tier(&frame, &frame, medium_aim, view, SkinCadenceTier::Low)
    );
    // Legs/head transform quantization: 0.3° rotates Smooth (1/64°) and Full (0.125°), but not
    // Low (1°) or Throttled (2°); exact multiples like 90° match across every tier.
    assert_ne!(
        quantize_transform_angle(0.0, SkinCadenceTier::Smooth),
        quantize_transform_angle(0.3, SkinCadenceTier::Smooth)
    );
    assert_eq!(
        quantize_transform_angle(0.0, SkinCadenceTier::Low),
        quantize_transform_angle(0.3, SkinCadenceTier::Low)
    );
    assert_eq!(
        quantize_transform_angle(90.0, SkinCadenceTier::Smooth),
        quantize_transform_angle(90.0, SkinCadenceTier::Throttled)
    );
}

fn synthetic_one_bone_mdx() -> etgold_models::MdxSkeleton {
    let mut bytes = Vec::with_capacity(240);
    bytes.extend_from_slice(etgold_models::MDX_MAGIC);
    bytes.extend_from_slice(&etgold_models::MDX_VERSION.to_le_bytes());
    bytes.resize(72, 0);
    bytes.extend_from_slice(&1_i32.to_le_bytes()); // num_frames
    bytes.extend_from_slice(&1_i32.to_le_bytes()); // num_bones
    bytes.extend_from_slice(&96_i32.to_le_bytes()); // ofs_frames
    bytes.extend_from_slice(&160_i32.to_le_bytes()); // ofs_bones
    bytes.extend_from_slice(&(-1_i32).to_le_bytes()); // torso_parent
    bytes.extend_from_slice(&240_i32.to_le_bytes()); // ofs_end
    bytes.resize(160, 0); // frame 0 header (52B) + 1 compressed bone (12B)
    bytes.extend_from_slice(b"root");
    bytes.resize(224, 0);
    bytes.extend_from_slice(&(-1_i32).to_le_bytes()); // parent
    bytes.extend_from_slice(&0.0_f32.to_le_bytes()); // torso_weight
    bytes.extend_from_slice(&0.0_f32.to_le_bytes()); // parent_dist
    bytes.extend_from_slice(&0_i32.to_le_bytes()); // flags
    etgold_models::MdxSkeleton::from_bytes(&bytes).expect("valid synthetic mdx")
}

fn synthetic_skinned_mdm(name: &str) -> MdmModel {
    let vertices = vec![
        etgold_models::MdmVertex {
            normal: glam::Vec3::Z,
            uv: [0.0, 0.0],
            first_weight: 0,
            num_weights: 1,
        },
        etgold_models::MdmVertex {
            normal: glam::Vec3::Z,
            uv: [1.0, 0.0],
            first_weight: 1,
            num_weights: 1,
        },
        etgold_models::MdmVertex {
            normal: glam::Vec3::Z,
            uv: [0.0, 1.0],
            first_weight: 2,
            num_weights: 1,
        },
    ];
    let weights = vec![
        etgold_models::MdmWeight {
            bone_index: 0,
            weight: 1.0,
            offset: glam::Vec3::new(0.0, 0.0, 0.0),
        },
        etgold_models::MdmWeight {
            bone_index: 0,
            weight: 1.0,
            offset: glam::Vec3::new(10.0, 0.0, 0.0),
        },
        etgold_models::MdmWeight {
            bone_index: 0,
            weight: 1.0,
            offset: glam::Vec3::new(0.0, 10.0, 0.0),
        },
    ];
    MdmModel {
        name: name.to_owned(),
        lod_scale: 1.0,
        lod_bias: 0.0,
        surfaces: vec![etgold_models::MdmSurface {
            name: "body".to_owned(),
            shader: "body_shader".to_owned(),
            shader_index: 0,
            min_lod: 3,
            vertices,
            weights,
            triangles: vec![[0, 1, 2]],
            collapse_map: vec![0, 0, 0],
            bone_references: vec![0],
            max_bone_index: Some(0),
        }],
        tags: Vec::new(),
    }
}

#[test]
fn body_template_cache_reuses_skinned_meshes_and_clears_on_reset() {
    let skeleton = Arc::new(synthetic_one_bone_mdx());
    let character = LoadedCharacter {
        char_path: "characters/temperate/axis/soldier.char".to_owned(),
        def: etgold_models::CharacterDef::default(),
        mesh: synthetic_skinned_mdm("body.mdm"),
        skin: None,
        accessories: Vec::new(),
        head: None,
        undressed_corpse: Some((synthetic_skinned_mdm("undressed.mdm"), None)),
        animations: etgold_models::CharacterAnimations::default(),
        skeletons: vec![Some(skeleton)],
        script: None,
        gib_models: Vec::new(),
        warnings: Vec::new(),
    };

    let mut cache = CharacterCache::default();
    let path = "characters/temperate/axis/soldier.char";
    let first = cache
        .get_or_build_body_template(path, &character, false)
        .expect("dressed template");
    let second = cache
        .get_or_build_body_template("CHARACTERS/TEMPERATE/AXIS/SOLDIER.CHAR", &character, false)
        .expect("case-insensitive cache hit");
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(first.surfaces.len(), 1);
    // Compact CPU-skinned fallback template uses Indices::U16 and drops constant-white
    // ATTRIBUTE_COLOR + stale frame-0 ATTRIBUTE_TANGENT.
    let cpu_mesh = &first.surfaces[0].1;
    assert!(matches!(
        cpu_mesh.indices(),
        Some(bevy::mesh::Indices::U16(_))
    ));
    assert!(cpu_mesh.attribute(Mesh::ATTRIBUTE_COLOR).is_none());
    assert!(cpu_mesh.attribute(Mesh::ATTRIBUTE_TANGENT).is_none());

    // Undressed corpse body is cached under a distinct key.
    let undressed = cache
        .get_or_build_body_template(path, &character, true)
        .expect("undressed template");
    assert!(!Arc::ptr_eq(&first, &undressed));
    assert_eq!(cache.body_templates.len(), 2);

    // Clearing the cache drops all body mesh templates cleanly.
    cache.clear();
    assert!(cache.body_templates.is_empty());
}

#[test]
fn single_part_attachment_collapses_wrapper_and_head_omits_shadow_caster() {
    use bevy::ecs::world::CommandQueue;
    use bevy::light::NotShadowCaster;

    use super::animate::should_disable_rig_shadows;
    use crate::render::bsp_loader::TextureCache;
    use crate::render::material::Q3MaterialAnimations;
    use crate::render::presets::RenderSettings;

    let mut meshes = Assets::<Mesh>::default();
    let mut std_mats = Assets::<StandardMaterial>::default();
    let mut q3_mats = Assets::<Q3EnhancedMaterial>::default();
    let mut anims = Q3MaterialAnimations::default();
    let mut images = Assets::<Image>::default();
    let mut textures = TextureCache::default();
    let settings = RenderSettings::default();
    let mesh = meshes.add(Cuboid::new(1.0, 1.0, 1.0));
    let mat = ModelMaterial::Standard(std_mats.add(StandardMaterial::default()));
    let ctx = Q3ModelAssetCtx {
        meshes: &mut meshes,
        materials: &mut std_mats,
        q3_materials: &mut q3_mats,
        material_animations: &mut anims,
        images: &mut images,
        textures: &mut textures,
        vfs: None,
        shaders: None,
        settings: &settings,
        material_cache: None,
    };

    let mut world = World::new();
    let mut queue = CommandQueue::default();
    let mut commands = Commands::new(&mut queue, &world);
    let root = commands.spawn(LightgridLit::new()).id();
    let pivot = commands.spawn(ChildOf(root)).id();
    let mut out = Vec::new();
    spawn_attachment(
        &mut commands,
        pivot,
        vec![(mesh, mat)],
        AttachKind::Head,
        false,
        false,
        &ctx,
        &mut out,
    );
    queue.apply(&mut world);

    // Single-part attachment collapses the empty wrapper and mounts directly under `pivot` with
    // `NotShadowCaster`.
    assert_eq!(out.len(), 1);
    let att_entity = out[0].entity;
    assert!(world.get::<Mesh3d>(att_entity).is_some());
    assert!(world.get::<NotShadowCaster>(att_entity).is_some());
    assert!(world.get::<Children>(att_entity).is_none());

    // Distant frozen live rigs disable shadow casting; near/throttled/preview rigs keep casting.
    assert!(should_disable_rig_shadows(CharacterAnimLod::Frozen, false));
    assert!(!should_disable_rig_shadows(CharacterAnimLod::Frozen, true));
    assert!(!should_disable_rig_shadows(CharacterAnimLod::Full, false));
    let throttled_disabled = should_disable_rig_shadows(CharacterAnimLod::Throttled, false);
    assert!(!throttled_disabled);
}

#[test]
fn static_md3_mesh_cache_deduplicates_by_normalized_vfs_path() {
    use bevy::asset::RenderAssetUsages;
    use bevy::mesh::Indices;

    let make_md3 = || etgold_models::Md3Model {
        name: "rank.md3".to_owned(),
        flags: 0,
        num_tags: 0,
        frames: vec![etgold_models::Md3Frame {
            mins: glam::Vec3::ZERO,
            maxs: glam::Vec3::ONE,
            local_origin: glam::Vec3::ZERO,
            radius: 1.0,
            name: String::new(),
        }],
        tag_names: Vec::new(),
        tag_poses: Vec::new(),
        surfaces: vec![etgold_models::Md3Surface {
            name: "rank".to_owned(),
            flags: 0,
            num_frames: 1,
            num_verts: 3,
            shaders: vec![etgold_models::Md3Shader {
                name: "gfx/hud/ranks/rank2".to_owned(),
                shader_index: 0,
            }],
            triangles: vec![[0, 1, 2]],
            uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            vertices: vec![
                etgold_models::Md3Vertex {
                    xyz: [0, 0, 0],
                    normal_encoded: 0,
                },
                etgold_models::Md3Vertex {
                    xyz: [64, 0, 0],
                    normal_encoded: 0,
                },
                etgold_models::Md3Vertex {
                    xyz: [0, 64, 0],
                    normal_encoded: 0,
                },
            ],
        }],
    };

    // Two distinct Md3Model allocations at different addresses share one cached GPU Handle<Mesh>
    // when keyed by normalized VFS path.
    let m1 = make_md3();
    let m2 = make_md3();
    assert_ne!(std::ptr::from_ref(&m1), std::ptr::from_ref(&m2));

    let mut cache = CharacterCache::default();
    let mut meshes = Assets::<Mesh>::default();
    let m1_meshes = cache.static_md3_meshes(
        "models/players/temperate/axis/rank.md3",
        &m1,
        false,
        &mut meshes,
    );
    let h1 = m1_meshes[0].1.clone();
    let m2_meshes = cache.static_md3_meshes(
        "MODELS\\PLAYERS\\TEMPERATE\\AXIS\\RANK.MD3",
        &m2,
        false,
        &mut meshes,
    );
    let h2 = m2_meshes[0].1.clone();
    assert_eq!(h1, h2);
    assert_eq!(meshes.len(), 1);

    let mesh = meshes.get(&h1).expect("cached static md3 mesh");
    assert_eq!(mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
    assert!(matches!(mesh.indices(), Some(Indices::U16(_))));
    assert!(mesh.attribute(Mesh::ATTRIBUTE_TANGENT).is_none());
}

#[test]
fn gpu_skinning_bevy_matrix_conversion_matches_cpu_skinning_exactly() {
    use super::gpu_skin::skin_gpu_vertex_bevy_cpu_ref;
    use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};
    use etgold_models::mdm::pack_vertex_gpu_skin;

    let m0 = glam::Mat4::from_rotation_translation(
        glam::Quat::from_rotation_z(0.9),
        glam::Vec3::new(12.0, -7.0, 18.0),
    );
    let m1 = glam::Mat4::from_rotation_translation(
        glam::Quat::from_rotation_x(-0.55),
        glam::Vec3::new(-5.0, 9.0, 4.0),
    );
    let pose = etgold_models::SkeletonPose {
        bone_matrices: vec![m0, m1],
    };
    let bones_bevy = [et_bone_mat4_to_bevy_3x4(m0), et_bone_mat4_to_bevy_3x4(m1)];

    let surface = etgold_models::MdmSurface {
        name: "body".to_owned(),
        shader: String::new(),
        shader_index: 0,
        min_lod: 1,
        vertices: vec![etgold_models::MdmVertex {
            normal: glam::Vec3::new(0.0, 1.0, 0.0),
            uv: [0.5, 0.5],
            first_weight: 0,
            num_weights: 2,
        }],
        weights: vec![
            etgold_models::MdmWeight {
                bone_index: 0,
                weight: 0.35,
                offset: glam::Vec3::new(3.0, -2.0, 6.0),
            },
            etgold_models::MdmWeight {
                bone_index: 1,
                weight: 0.65,
                offset: glam::Vec3::new(-4.0, 5.0, 2.0),
            },
        ],
        triangles: Vec::new(),
        collapse_map: vec![0],
        bone_references: vec![0, 1],
        max_bone_index: Some(1),
    };

    let mut cpu_pos = Vec::new();
    let mut cpu_nrm = Vec::new();
    etgold_models::skin_surface_into(&surface, &pose, None, &mut cpu_pos, &mut cpu_nrm)
        .expect("cpu skin");
    let expected_pos = et_to_bevy_pos(cpu_pos[0]);
    let expected_nrm = et_to_bevy_normal(cpu_nrm[0]);

    let skin = pack_vertex_gpu_skin(surface.vertex_weights(&surface.vertices[0]));
    // Tangent orthogonal to bone-0 local normal `(0, 1, 0)_et -> (0, 0, -1)_bevy`.
    let local_tangent = Vec4::new(1.0, 0.0, 0.0, 1.0);
    let (gpu_pos, gpu_nrm, gpu_tan) = skin_gpu_vertex_bevy_cpu_ref(
        &skin,
        surface.vertices[0].normal,
        Some(local_tangent),
        &bones_bevy,
    );
    assert!(
        (gpu_pos - expected_pos).length() < 1e-4,
        "{gpu_pos:?} vs {expected_pos:?}"
    );
    assert!(
        (gpu_nrm - expected_nrm).length() < 1e-4,
        "{gpu_nrm:?} vs {expected_nrm:?}"
    );
    let tan = gpu_tan.expect("rotated tangent");
    assert!((tan.truncate().length() - 1.0).abs() < 1e-4);
    assert!(tan.truncate().dot(gpu_nrm).abs() < 1e-4);
    assert_eq!(tan.w, 1.0);
    assert_eq!(pack_mdm_bone_indices([0, 1, 127, 42]), 0x2A7F_0100);
}

#[test]
fn gpu_body_mesh_shares_render_world_lods_u16_indices_and_drops_color_attribute() {
    use bevy::asset::RenderAssetUsages;
    use bevy::mesh::Indices;

    let skeleton = Arc::new(synthetic_one_bone_mdx());
    let character = LoadedCharacter {
        char_path: "characters/temperate/axis/soldier.char".to_owned(),
        def: etgold_models::CharacterDef::default(),
        mesh: synthetic_skinned_mdm("body.mdm"),
        skin: None,
        accessories: Vec::new(),
        head: None,
        undressed_corpse: None,
        animations: etgold_models::CharacterAnimations::default(),
        skeletons: vec![Some(skeleton)],
        script: None,
        gib_models: Vec::new(),
        warnings: Vec::new(),
    };

    let mut cache = CharacterCache::default();
    cache.set_gpu_skinning_enabled(true);
    let mut meshes = Assets::<Mesh>::default();
    let path = "characters/temperate/axis/soldier.char";

    let plain_a = cache
        .get_or_build_gpu_body_surfaces(path, &character, false, false, &mut meshes)
        .expect("gpu body set");
    let plain_b = cache
        .get_or_build_gpu_body_surfaces(
            "CHARACTERS/TEMPERATE/AXIS/SOLDIER.CHAR",
            &character,
            false,
            false,
            &mut meshes,
        )
        .expect("cached gpu body set");
    assert!(Arc::ptr_eq(&plain_a, &plain_b));
    assert_eq!(plain_a.surfaces.len(), 1);
    let surf = &plain_a.surfaces[0];
    assert!(!surf.lod_meshes.is_empty());
    let gpu_mesh = meshes.get(&surf.lod_meshes[0]).expect("gpu mesh asset");
    assert_eq!(gpu_mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
    assert!(matches!(gpu_mesh.indices(), Some(Indices::U16(_))));
    assert!(gpu_mesh.attribute(Mesh::ATTRIBUTE_COLOR).is_none());
    assert!(gpu_mesh.attribute(Mesh::ATTRIBUTE_TANGENT).is_none());
    assert!(gpu_mesh.attribute(ATTRIBUTE_MDM_BONE_INDICES).is_some());
    assert!(gpu_mesh.attribute(ATTRIBUTE_MDM_BONE_WEIGHTS).is_some());
    assert!(gpu_mesh.attribute(ATTRIBUTE_MDM_OFFSET_0).is_some());
    assert!(gpu_mesh.attribute(ATTRIBUTE_MDM_OFFSET_3).is_some());

    // Normal-mapped body meshes carry bone-local tangents for live GPU rotation.
    let norm_set = cache
        .get_or_build_gpu_body_surfaces(path, &character, false, true, &mut meshes)
        .expect("normal-mapped gpu body set");
    let norm_mesh = meshes
        .get(&norm_set.surfaces[0].lod_meshes[0])
        .expect("normal-mapped gpu mesh");
    assert!(norm_mesh.attribute(Mesh::ATTRIBUTE_TANGENT).is_some());
    assert!(norm_mesh.attribute(Mesh::ATTRIBUTE_COLOR).is_none());

    cache.clear();
    assert!(cache.gpu_skinning_enabled());
    assert!(cache.gpu_body_surfaces.is_empty());
}

#[test]
fn bone_palette_atlas_allocates_writes_flushes_and_reclaims_slots() {
    use super::gpu_skin::{MDM_LIGHT_TEXEL_BASE, MDM_PALETTE_TEX_HEIGHT, MDM_PALETTE_TEX_WIDTH};

    let mut world = World::new();
    let e1 = world.spawn_empty().id();
    let e2 = world.spawn_empty().id();
    let e3 = world.spawn_empty().id();

    let mut atlas = MdmBonePaletteAtlas::default();
    let s1 = atlas.alloc_slot(e1).expect("slot 1");
    let s2 = atlas.alloc_slot(e2).expect("slot 2");
    assert_eq!(s1, 1);
    assert_eq!(s2, 2);
    assert_eq!(atlas.alloc_slot(e1), Some(s1));

    let bone_m = glam::Mat4::from_translation(glam::Vec3::new(10.0, 20.0, 30.0));
    atlas.write_rig_pose(s1, &[bone_m]);
    let expected = et_bone_mat4_to_bevy_3x4(bone_m);
    assert_eq!(atlas.read_texel(s1 as usize, 0), expected[0]);
    assert_eq!(atlas.read_texel(s1 as usize, 1), expected[1]);
    assert_eq!(atlas.read_texel(s1 as usize, 2), expected[2]);
    // Row 0 stays identity fallback.
    assert_eq!(atlas.read_texel(0, 0), Vec4::new(1.0, 0.0, 0.0, 0.0));

    let dir_key = LightgridVariantKey::directional(
        Vec3::new(0.2, 0.25, 0.3),
        Vec3::new(0.6, 0.5, 0.4),
        Vec3::Y,
    );
    atlas.write_rig_lightgrid(s1, Some((dir_key, dir_key)), 1.1, false);
    let lg0 = atlas.read_texel(s1 as usize, MDM_LIGHT_TEXEL_BASE);
    let lg1 = atlas.read_texel(s1 as usize, MDM_LIGHT_TEXEL_BASE + 1);
    assert_eq!(lg0.w, 1.0);
    assert!((lg1.w - 1.1).abs() < 1e-5);

    let mut images = Assets::<Image>::default();
    atlas.flush_to_image(&mut images);
    let img = images
        .get(&MDM_BONE_PALETTE_TEXTURE_HANDLE)
        .expect("flushed bone palette texture");
    assert_eq!(img.texture_descriptor.size.width, MDM_PALETTE_TEX_WIDTH);
    assert_eq!(img.texture_descriptor.size.height, MDM_PALETTE_TEX_HEIGHT);

    // Dead rig slot reclamation recycles slot 1 for e3.
    atlas.reclaim_dead_slots(|e| e != e1);
    assert_eq!(atlas.slot_for(e1), None);
    assert_eq!(atlas.alloc_slot(e3), Some(s1));

    // Shared MdmSkinnedMaterial deduplicates by shader+textures and invalidates on epoch change.
    let mut mdm_mats = Assets::<MdmSkinnedMaterial>::default();
    let base = StandardMaterial::default();
    let h1 = atlas.get_or_insert_material("models/players/body", &base, false, 1, &mut mdm_mats);
    let h2 = atlas.get_or_insert_material("MODELS/PLAYERS/BODY", &base, false, 1, &mut mdm_mats);
    assert_eq!(h1, h2);
    let h3 = atlas.get_or_insert_material("models/players/body", &base, false, 2, &mut mdm_mats);
    assert_ne!(h1, h3);

    assert!(mdm_gpu_skinning_enabled(None));
    assert!(!mdm_gpu_skinning_enabled(Some("0")));
    assert!(!mdm_gpu_skinning_enabled(Some("off")));
}

#[test]
fn parallel_pose_eval_matches_serial_pose_eval() {
    use super::animate::{PoseEvalJob, evaluate_pose_jobs};
    use crate::render::ragdoll::RagdollQuality;

    let skeleton = Arc::new(synthetic_one_bone_mdx());
    let character = Arc::new(LoadedCharacter {
        char_path: "characters/temperate/axis/soldier.char".to_owned(),
        def: etgold_models::CharacterDef::default(),
        mesh: synthetic_skinned_mdm("body.mdm"),
        skin: None,
        accessories: Vec::new(),
        head: None,
        undressed_corpse: None,
        animations: etgold_models::CharacterAnimations::default(),
        skeletons: vec![Some(skeleton)],
        script: None,
        gib_models: Vec::new(),
        warnings: Vec::new(),
    });

    let mut world = World::new();
    let frame = LerpFrame::default();
    let pose_key = character_pose_key_for_tier(
        &frame,
        &frame,
        glam::Vec3::ZERO,
        RigView::FULL,
        SkinCadenceTier::Full,
    );
    let mut jobs: Vec<PoseEvalJob> = (0..6)
        .map(|i| PoseEvalJob {
            entity: world.spawn_empty().id(),
            character: Arc::clone(&character),
            undressed: false,
            legs: frame.clone(),
            torso: frame.clone(),
            torso_offset: glam::Vec3::new(0.0, (i as f32) * 5.0, 0.0),
            seated: false,
            lod_fraction: 1.0,
            pose_key,
            cadence_tier: SkinCadenceTier::Full,
            stagger_slot: i,
            dead: false,
            ragdoll_owns: false,
            ragdoll_quality: RagdollQuality::Full,
            body_origin: None,
            head_angles: glam::Vec3::ZERO,
            torso_angles: glam::Vec3::ZERO,
            cpu_surface_indices: vec![0],
            bone_matrices: Vec::new(),
            cpu_surfaces: Vec::new(),
            cpu_surface_pool: Vec::new(),
            ok: false,
        })
        .collect();

    evaluate_pose_jobs(&mut jobs);
    let mut expected = Vec::new();
    for job in &jobs {
        assert!(job.ok);
        character
            .evaluate_pose_into(&job.legs, &job.torso, job.torso_offset, &mut expected)
            .expect("serial eval");
        assert_eq!(job.bone_matrices, expected);
    }
}

#[test]
fn character_cache_retains_entries_across_rescoped_vfs_and_clears_on_layer_change() {
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    let pid = std::process::id();
    let root = std::env::temp_dir().join(format!("etgold-char-cache-rescope-{pid}"));
    let _ = std::fs::remove_dir_all(&root);
    let etmain = root.join("etmain");
    std::fs::create_dir_all(&etmain).unwrap();

    let write_pk3 = |name: &str, entries: &[(&str, &[u8])]| {
        let file = std::fs::File::create(etmain.join(name)).unwrap();
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for &(entry, bytes) in entries {
            writer.start_file(entry, opts).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    };
    write_pk3(
        "pak0.pk3",
        &[
            ("maps/oasis.bsp", b"oasis"),
            ("maps/goldrush.bsp", b"goldrush"),
        ],
    );
    write_pk3("custom_map.pk3", &[("maps/custom.bsp", b"custom")]);

    let base = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain")).unwrap();
    let mut oasis = base.rescoped();
    oasis.set_local_map_scope(Some("oasis"));
    let vfs_oasis = Arc::new(oasis);

    let mut goldrush = base.rescoped();
    goldrush.set_local_map_scope(Some("goldrush"));
    let vfs_goldrush = Arc::new(goldrush);

    let mut custom = base.rescoped();
    custom.set_local_map_scope(Some("custom"));
    let vfs_custom = Arc::new(custom);

    let mut cache = CharacterCache::default();
    cache.sync_vfs(&vfs_oasis);
    let _ = cache.get_or_load(&vfs_oasis, "characters/temperate/axis/soldier.char");
    assert_eq!(cache.characters.len(), 1);

    // Rescoped VFS with identical active layers keeps cached character entries.
    cache.sync_vfs(&vfs_goldrush);
    assert_eq!(cache.characters.len(), 1);

    // Activating custom_map.pk3 changes active layers and clears cached characters.
    cache.sync_vfs(&vfs_custom);
    assert!(cache.characters.is_empty());

    let _ = std::fs::remove_dir_all(&root);
}

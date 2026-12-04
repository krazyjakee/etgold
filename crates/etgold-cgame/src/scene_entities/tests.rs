use etgold_models::animscript::{
    ANIMFL_FIRINGANIM, AnimScript, BodyPart, CharacterAnimation, CharacterAnimations,
    ScriptAnimPart, ScriptCommand, ScriptItem, event, movetype,
};
use glam::Vec3;

use super::types::{ENTITYNUM_WORLD, SMOKE_GRENADE_INITIAL_RAW_RADIUS};
use super::*;
use crate::bg_public::{EF_CROUCHING, EF_FIRING, ET_GAMEMODEL, ET_MISSILE, ET_PLAYER};
use crate::classes::{PlayerClass, Team};
use crate::engine_api::{CGameOutput, CGameRenderEvent, DecalKind, ShotHand, VfxKind};
use crate::objectives::{CS_MODELS, CS_PLAYERS, CS_SKINS, PlayerInfo};
use crate::weapons::WeaponId;

fn sample_animations_and_script() -> (CharacterAnimations, AnimScript) {
    let make_anim = |name: &str, flags: u32, mt_bit: u32| CharacterAnimation {
        name: name.to_owned(),
        mdx_index: 0,
        first_frame: 0,
        num_frames: 10,
        loop_frames: -1,
        frame_lerp: 50,
        initial_lerp: 50,
        move_speed: 0,
        anim_blend: 0,
        priority: 0,
        flags,
        movetype: mt_bit,
        duration: 550,
    };
    let anims = CharacterAnimations {
        mdx_paths: vec!["animations/human/base/body.mdx".to_owned()],
        animations: vec![
            make_anim("alert_idle_2h", 0, 1 << movetype::IDLE),
            make_anim("crouch_idle_2h", 0, 1 << movetype::IDLECR),
            make_anim("firing_2h", ANIMFL_FIRINGANIM, 0),
            make_anim("run_2h", 0, 1 << movetype::RUN),
            make_anim("both_death1", 0, 1 << movetype::DEAD),
        ],
    };
    let mut script_anims = vec![vec![Vec::new(); 29]; 4];
    script_anims[2][movetype::IDLE].push(ScriptItem {
        conditions: Vec::new(),
        commands: vec![ScriptCommand {
            parts: [
                Some(ScriptAnimPart {
                    body_part: BodyPart::Both,
                    anim_index: 0,
                    duration: 500,
                }),
                None,
            ],
            sound: None,
        }],
    });
    script_anims[2][movetype::IDLECR].push(ScriptItem {
        conditions: Vec::new(),
        commands: vec![ScriptCommand {
            parts: [
                Some(ScriptAnimPart {
                    body_part: BodyPart::Both,
                    anim_index: 1,
                    duration: 500,
                }),
                None,
            ],
            sound: None,
        }],
    });
    script_anims[2][movetype::RUN].push(ScriptItem {
        conditions: Vec::new(),
        commands: vec![ScriptCommand {
            parts: [
                Some(ScriptAnimPart {
                    body_part: BodyPart::Legs,
                    anim_index: 3,
                    duration: 500,
                }),
                None,
            ],
            sound: None,
        }],
    });
    let mut events = vec![Vec::new(); 23];
    events[event::FIREWEAPON].push(ScriptItem {
        conditions: Vec::new(),
        commands: vec![ScriptCommand {
            parts: [
                Some(ScriptAnimPart {
                    body_part: BodyPart::Torso,
                    anim_index: 2,
                    duration: 200,
                }),
                None,
            ],
            sound: None,
        }],
    });
    let script = AnimScript {
        anims: script_anims,
        canned: vec![Vec::new(); 29],
        events,
        defines: vec![Vec::new(); 24],
        warnings: Vec::new(),
    };
    (anims, script)
}

#[test]
fn builds_exact_player_entity_state_configstrings_and_render_event() {
    let entities = vec![SceneEntity::Player(ScenePlayerEntity {
        team: Team::Allies,
        class: PlayerClass::Soldier,
        weapon: WeaponId::Flamethrower,
        pos: Vec3::new(1200.0, -540.0, 380.0),
        angles: Vec3::new(0.0, 135.0, 0.0),
        legs: Some(SceneAnimRef::Name("idle".to_owned())),
        torso: Some(SceneAnimRef::Name("firing".to_owned())),
        firing: true,
        rank: 4,
        crouch: false,
        prone: false,
        dead: false,
        name: Some("Hans".to_owned()),
        character: None,
    })];

    let bundle = build_synthetic_scene(&entities);
    assert_eq!(bundle.players.len(), 1);
    let p = &bundle.players[0];
    assert_eq!(p.client_num, 1);
    assert_eq!(p.entity.number, 1);
    assert_eq!(p.entity.e_type, ET_PLAYER);
    assert_eq!(p.entity.e_flags, EF_FIRING);
    assert_eq!(p.entity.origin, Vec3::new(1200.0, -540.0, 380.0));
    assert_eq!(p.entity.angles, Vec3::new(0.0, 135.0, 0.0));
    assert_eq!(p.entity.weapon, WeaponId::Flamethrower.as_i32());
    assert_eq!(p.entity.state.ground_entity_num, ENTITYNUM_WORLD);
    assert_eq!(
        p.render_event,
        CGameRenderEvent::EntitySync {
            entity_num: 1,
            origin: Vec3::new(1200.0, -540.0, 380.0),
            angles_deg: Vec3::new(0.0, 135.0, 0.0),
            inline_model: None,
            model_path: None,
            weapon: Some(WeaponId::Flamethrower),
            e_type: ET_PLAYER,
        }
    );

    let cs = bundle
        .configstrings
        .get(&(CS_PLAYERS + 1))
        .expect("CS_PLAYERS + 1 must be synthesized");
    let parsed = PlayerInfo::parse_configstring(1, cs).expect("valid player configstring");
    assert_eq!(parsed.clean_name, "Hans");
    assert_eq!(parsed.team, Team::Allies);
    assert_eq!(parsed.class, PlayerClass::Soldier);
    assert_eq!(parsed.weapon, WeaponId::Flamethrower);
    assert_eq!(parsed.rank, 4);

    let shot = build_synthetic_fire_shot(p);
    assert_eq!(shot.shooter_entity_num, 1);
    assert_eq!(shot.weapon, WeaponId::Flamethrower);
    assert_eq!(shot.hand, ShotHand::Main);
    assert_eq!(shot.e_flags, EF_FIRING);
}

#[test]
fn builds_exact_model_dlight_and_effect_records() {
    let entities = vec![
        SceneEntity::Model(SceneModelEntity {
            model: "models/mapobjects/crate.md3".to_owned(),
            pos: Vec3::new(10.0, 20.0, 30.0),
            angles: Vec3::new(0.0, 90.0, 0.0),
            scale: 1.5,
            skin: Some("models/mapobjects/crate_snow.skin".to_owned()),
        }),
        SceneEntity::Dlight(SceneDlightEntity {
            pos: Vec3::new(50.0, 60.0, 70.0),
            color: [1.0, 0.6, 0.3],
            radius: 300.0,
            intensity: 1.25,
        }),
        SceneEntity::Effect(SceneEffectEntity {
            etgfx: "explosion_grenade".to_owned(),
            pos: Vec3::new(100.0, 200.0, 10.0),
            at_ms: 200,
            dir: Vec3::Z,
            scale: 1.0,
            radius: None,
        }),
        SceneEntity::Effect(SceneEffectEntity {
            etgfx: "smoke_grenade".to_owned(),
            pos: Vec3::new(120.0, 210.0, 10.0),
            at_ms: 300,
            dir: Vec3::Z,
            scale: 1.0,
            radius: None,
        }),
    ];

    let bundle = build_synthetic_scene(&entities);
    assert_eq!(bundle.models.len(), 1);
    let m = &bundle.models[0];
    assert_eq!(m.entity_num, SYNTHETIC_MODEL_BASE_ENTITY);
    assert_eq!(m.entity.e_type, ET_GAMEMODEL);
    assert_eq!(m.entity.state.modelindex, 1);
    assert_eq!(m.entity.state.modelindex2, 1);
    assert_eq!(m.entity.state.angles2, Vec3::splat(1.5));
    assert_eq!(
        bundle
            .configstrings
            .get(&(CS_MODELS + 1))
            .map(String::as_str),
        Some("models/mapobjects/crate.md3")
    );
    assert_eq!(
        bundle
            .configstrings
            .get(&(CS_SKINS + 1))
            .map(String::as_str),
        Some("models/mapobjects/crate_snow.skin")
    );
    assert_eq!(
        m.render_event,
        CGameRenderEvent::EntitySync {
            entity_num: SYNTHETIC_MODEL_BASE_ENTITY,
            origin: Vec3::new(10.0, 20.0, 30.0),
            angles_deg: Vec3::new(0.0, 90.0, 0.0),
            inline_model: None,
            model_path: Some("models/mapobjects/crate.md3".into()),
            weapon: None,
            e_type: ET_GAMEMODEL,
        }
    );

    assert_eq!(bundle.dlights.len(), 1);
    assert_eq!(
        bundle.dlights[0],
        CGameRenderEvent::ScriptedLight {
            entity_num: SYNTHETIC_DLIGHT_BASE_ENTITY,
            origin: Vec3::new(50.0, 60.0, 70.0),
            color: [1.0, 0.6, 0.3],
            intensity: 1.25,
            radius: 300.0,
        }
    );

    assert_eq!(bundle.effects.len(), 2);
    let mut out = CGameOutput::new();
    emit_builtin_scene_effect(
        bundle.effects[0].builtin.expect("grenade builtin"),
        &bundle.effects[0].spec,
        &mut out,
    );
    assert_eq!(out.vfx.len(), 1);
    assert_eq!(out.vfx[0].kind, VfxKind::Explosion);
    assert_eq!(out.vfx[0].scale, 1.0);
    assert_eq!(out.decals.len(), 1);
    assert_eq!(out.decals[0].kind, DecalKind::BlastScorch);
    assert_eq!(out.lights.len(), 1);

    let (smoke_ent, smoke_sync) =
        build_continuous_effect_entity(&bundle.effects[1], 0).expect("smoke canister");
    assert_eq!(smoke_ent.e_type, ET_MISSILE);
    assert_eq!(smoke_ent.weapon, WeaponId::SmokeGrenade.as_i32());
    assert_eq!(
        smoke_ent.state.effect1_time,
        SMOKE_GRENADE_INITIAL_RAW_RADIUS
    );
    assert!(matches!(
        smoke_sync,
        CGameRenderEvent::EntitySync {
            e_type: ET_MISSILE,
            weapon: Some(WeaponId::SmokeGrenade),
            ..
        }
    ));
}

#[test]
fn resolves_animation_names_indices_and_warns_on_unknown() {
    let (anims, script) = sample_animations_and_script();

    // Script movetype name (`idle`, `run`, `crouch`)
    assert_eq!(
        resolve_character_anim_tables(
            &anims,
            Some(&script),
            BodyPart::Legs,
            Some(&SceneAnimRef::Name("idle".to_owned())),
            WeaponId::Mp40.as_i32(),
            0,
            1,
        ),
        (0, None)
    );
    assert_eq!(
        resolve_character_anim_tables(
            &anims,
            Some(&script),
            BodyPart::Legs,
            Some(&SceneAnimRef::Name("run".to_owned())),
            WeaponId::Mp40.as_i32(),
            0,
            1,
        ),
        (3, None)
    );
    // Script event alias (`firing`)
    assert_eq!(
        resolve_character_anim_tables(
            &anims,
            Some(&script),
            BodyPart::Torso,
            Some(&SceneAnimRef::Name("firing".to_owned())),
            WeaponId::Flamethrower.as_i32(),
            EF_FIRING,
            1,
        ),
        (2, None)
    );
    // Direct `.anim` clip name
    assert_eq!(
        resolve_character_anim_tables(
            &anims,
            Some(&script),
            BodyPart::Legs,
            Some(&SceneAnimRef::Name("both_death1".to_owned())),
            WeaponId::Mp40.as_i32(),
            0,
            1,
        ),
        (4, None)
    );
    // Numeric index valid and out-of-range
    assert_eq!(
        resolve_character_anim_tables(
            &anims,
            Some(&script),
            BodyPart::Torso,
            Some(&SceneAnimRef::Index(2)),
            WeaponId::Mp40.as_i32(),
            0,
            1,
        ),
        (2, None)
    );
    let (fallback, warn_idx) = resolve_character_anim_tables(
        &anims,
        Some(&script),
        BodyPart::Torso,
        Some(&SceneAnimRef::Index(99)),
        WeaponId::Mp40.as_i32(),
        0,
        1,
    );
    assert_eq!(fallback, 0);
    assert!(warn_idx.expect("warning").contains("99"));

    // Unknown name falls back cleanly to crouch idle when crouched
    let (fallback_crouch, warn_name) = resolve_character_anim_tables(
        &anims,
        Some(&script),
        BodyPart::Legs,
        Some(&SceneAnimRef::Name("does_not_exist".to_owned())),
        WeaponId::Mp40.as_i32(),
        EF_CROUCHING,
        1,
    );
    assert_eq!(fallback_crouch, 1);
    assert!(warn_name.expect("warning").contains("does_not_exist"));
}

#[test]
fn parses_all_teams_classes_and_weapons() {
    assert_eq!(parse_scene_team("axis"), Some(Team::Axis));
    assert_eq!(parse_scene_team("ALLIES"), Some(Team::Allies));
    assert_eq!(parse_scene_team("spectator"), Some(Team::Spectator));
    assert_eq!(parse_scene_team("bogus"), None);

    assert_eq!(parse_scene_class("soldier"), Some(PlayerClass::Soldier));
    assert_eq!(parse_scene_class("medic"), Some(PlayerClass::Medic));
    assert_eq!(parse_scene_class("engineer"), Some(PlayerClass::Engineer));
    assert_eq!(parse_scene_class("fieldops"), Some(PlayerClass::FieldOps));
    assert_eq!(parse_scene_class("covertops"), Some(PlayerClass::CovertOps));
    assert_eq!(parse_scene_class("sniper"), None);

    assert_eq!(
        parse_scene_weapon("flamethrower"),
        Some(WeaponId::Flamethrower)
    );
    assert_eq!(parse_scene_weapon("WP_MP40"), Some(WeaponId::Mp40));
    assert_eq!(parse_scene_weapon("thompson"), Some(WeaponId::Thompson));
    assert_eq!(
        parse_scene_weapon("panzerfaust"),
        Some(WeaponId::Panzerfaust)
    );
    assert_eq!(
        parse_scene_weapon("mobile_mg42"),
        Some(WeaponId::MobileMg42)
    );
    assert_eq!(parse_scene_weapon("laser_cannon"), None);

    for team in [Team::Axis, Team::Allies] {
        for class in PlayerClass::ALL {
            assert!(stock_character_path(team, class).is_some());
            assert_ne!(default_weapon_for(team, class), WeaponId::None);
        }
    }
    assert_eq!(
        stock_character_path(Team::Spectator, PlayerClass::Soldier),
        None
    );
}

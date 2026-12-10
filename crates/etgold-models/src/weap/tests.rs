use super::config::WEAP_TOGGLEBIT;
use super::*;

const MP40: &str = r#"weaponDef
{
	// This basically fills out weaponInfo_t
	client {
		standModel			"models/weapons2/mp40/mp40_stand.mdc"	// stand
		pickupModel			"models/weapons2/mp40/mp40.md3"
		weaponConfig		"models/weapons2/mp40/weapon.cfg"
		handsModel			"models/weapons2/mp40/v_mp40_hand.mdc"
		flashDlightColor	1.0 0.6 0.23
		flashSound			"sound/weapons/mp40/mp40_fire.wav"
		weaponSelectedIcon	"icons/iconw_mp40_1_select"
		//missileModel		""
		ejectBrassFunc		"MachineGunEjectBrass"
		firstPerson {
			model			"models/weapons2/mp40/v_mp40.md3"
			flashModel		"models/weapons2/mp40/v_mp40_flash.mdc"
			weaponLink
			{
				part 0
				{
					tag		"tag_barrel"
					model	"models/weapons2/mp40/v_mp40_barrel.mdc"
				}
				part 2
				{
					tag		"tag_barrel3"
					model	"models/weapons2/mp40/v_mp40_barrel3.mdc"
					axisskin	"models/weapons2/mp40/mp40_axis.skin"
					alliedskin	"models/weapons2/mp40/mp40_allied.skin"
				}
			}
		}
		thirdPerson {
			model			"models/weapons2/mp40/ss_mp40.md3"
			flashmodel		"models/weapons2/mp40/mp40_flash.mdc"
		}
	}
}"#;

#[test]
fn parses_stock_style_weap() {
    let w = WeaponFile::parse(MP40).unwrap();
    assert_eq!(
        w.hands_model.as_deref(),
        Some("models/weapons2/mp40/v_mp40_hand.mdc")
    );
    assert_eq!(
        w.pickup_model.as_deref(),
        Some("models/weapons2/mp40/mp40.md3")
    );
    assert_eq!(
        w.stand_model.as_deref(),
        Some("models/weapons2/mp40/mp40_stand.mdc")
    );
    assert_eq!(
        w.weapon_config.as_deref(),
        Some("models/weapons2/mp40/weapon.cfg")
    );
    assert_eq!(w.missile_model, None);
    assert_eq!(w.flash_dlight_color, Some([1.0, 0.6, 0.23]));
    assert_eq!(
        w.sounds.flash,
        vec!["sound/weapons/mp40/mp40_fire.wav".to_owned()]
    );
    assert_eq!(
        w.icons.selected_icon.as_deref(),
        Some("icons/iconw_mp40_1_select")
    );
    assert_eq!(
        w.first_person.model.as_deref(),
        Some("models/weapons2/mp40/v_mp40.md3")
    );
    assert_eq!(
        w.first_person.flash_model.as_deref(),
        Some("models/weapons2/mp40/v_mp40_flash.mdc")
    );
    assert_eq!(w.first_person.parts.len(), 2);
    assert_eq!(w.first_person.parts[1].index, 2);
    assert_eq!(w.first_person.parts[1].tag, "tag_barrel3");
    assert_eq!(
        w.first_person.parts[1].axis_skin.as_deref(),
        Some("models/weapons2/mp40/mp40_axis.skin")
    );
    assert_eq!(
        w.third_person.model.as_deref(),
        Some("models/weapons2/mp40/ss_mp40.md3")
    );
    assert_eq!(
        w.third_person.flash_model.as_deref(),
        Some("models/weapons2/mp40/mp40_flash.mdc")
    );
}

#[test]
fn parses_missile_and_rejects_structural_garbage() {
    let w = WeaponFile::parse(
        "weaponDef { client { missileModel \"models/ammo/grenade1.md3\" droppedAnglesHack } }",
    )
    .unwrap();
    assert_eq!(w.missile_model.as_deref(), Some("models/ammo/grenade1.md3"));
    assert!(w.dropped_angles_hack);
    assert!(WeaponFile::parse("client { }").is_err());
    assert!(WeaponFile::parse("weaponDef { client { ").is_err());
    let bad_part = WeaponFile::parse_with_diagnostics(
        "weaponDef { client { firstPerson { weaponLink { part 12 { } } } } }",
    )
    .unwrap();
    assert!(bad_part.file.first_person.parts.is_empty());
    assert_eq!(bad_part.diagnostics.len(), 1);
}

#[test]
fn keeps_mod_models_brass_and_dyn_fov_fields() {
    // Stock `landmine.weap` marker flags, plus the brass / ET:Legacy FOV view keys.
    let w = WeaponFile::parse(
        r#"weaponDef { client {
                ejectBrassFunc "MachineGunEjectBrass"
            modModel 0 "models/multiplayer/mine_marker/allied_marker.md3"
            modModel 1 "models/multiplayer/mine_marker/axis_marker.md3"
            firstPerson {
                model "models/weapons2/thompson/v_thompson.md3"
                flashScale 0.8
                ejectBrassOffset 16 -4 24
                dynFov90 -1 2 0.5
                dynFov120 -2 4 1
            }
        } }"#,
    )
    .unwrap();
    assert_eq!(
        w.mod_models[0].as_deref(),
        Some("models/multiplayer/mine_marker/allied_marker.md3")
    );
    assert_eq!(
        w.mod_models[1].as_deref(),
        Some("models/multiplayer/mine_marker/axis_marker.md3")
    );
    assert!(w.mod_models[2..].iter().all(Option::is_none));
    assert_eq!(w.eject_brass_func.as_deref(), Some("MachineGunEjectBrass"));
    assert_eq!(w.first_person.flash_scale, Some(0.8));
    assert_eq!(w.first_person.eject_brass_offset, Some([16.0, -4.0, 24.0]));
    assert_eq!(w.first_person.dyn_fov_90, Some([-1.0, 2.0, 0.5]));
    assert_eq!(w.first_person.dyn_fov_120, Some([-2.0, 4.0, 1.0]));
    let oob = WeaponFile::parse_with_diagnostics(
        "weaponDef { client { modModel 6 \"x.md3\" flashSound \"sound/ok.wav\" } }",
    )
    .unwrap();
    assert!(
        oob.file.mod_models.iter().all(Option::is_none),
        "modModel slots are 0..6"
    );
    assert_eq!(oob.file.sounds.flash, vec!["sound/ok.wav".to_owned()]);
    assert_eq!(oob.diagnostics.len(), 1);
}

#[test]
fn parses_all_sound_and_icon_fields_and_ignores_empty_strings() {
    let script = r#"weaponDef
        {
            client {
                pickupSound         "sound/misc/w_pkup.wav"
            flashSound          "sound/mod/mp40_fire1.wav"
            flashSound          "sound/mod/mp40_fire2.wav"
            flashSound          ""
            flashEchoSound      "sound/mod/mp40_far1.wav"
            lastShotSound       "sound/mod/mp40_last.wav"
            readySound          "sound/mod/idle.wav"
            firingSound         "sound/mod/firing.wav"
            overheatSound       "sound/mod/heat.wav"
            reloadSound         "sound/mod/reload.wav"
            reloadFastSound     "sound/mod/reload_fast.wav"
            spinupSound         "sound/mod/spinup.wav"
            spindownSound       "sound/mod/spindown.wav"
            switchSound         "sound/mod/switch.wav"
            noAmmoSound         "sound/mod/dry.wav"
            missileSound        "sound/mod/fly.wav"
            missileFallSound    "sound/mod/fall.wav"
            weaponIcon          "icons/mod_mp40"
            weaponIconScale     2
            weaponSelectedIcon  "icons/mod_mp40_select"
            weaponSimpleIcon    "simpleicons/mod_mp40"
            weaponSimpleIconScale 2 1
            weaponCardIcon      "gfx/limbo/mod_card"
            weaponCardScale     1 1
            weaponCardPointS    0 1
            weaponCardPointT    0.625 0.75
            impactSound {
                default 5 "sound/weapons/impact/stone"
            }
        }
    }"#;
    let w = WeaponFile::parse(script).unwrap();
    assert_eq!(w.sounds.pickup.as_deref(), Some("sound/misc/w_pkup.wav"));
    assert_eq!(
        w.sounds.flash,
        vec![
            "sound/mod/mp40_fire1.wav".to_owned(),
            "sound/mod/mp40_fire2.wav".to_owned(),
        ]
    );
    assert_eq!(
        w.sounds.flash_echo,
        vec!["sound/mod/mp40_far1.wav".to_owned()]
    );
    assert_eq!(
        w.sounds.last_shot,
        vec!["sound/mod/mp40_last.wav".to_owned()]
    );
    assert_eq!(w.sounds.ready.as_deref(), Some("sound/mod/idle.wav"));
    assert_eq!(w.sounds.firing.as_deref(), Some("sound/mod/firing.wav"));
    assert_eq!(w.sounds.overheat.as_deref(), Some("sound/mod/heat.wav"));
    assert_eq!(w.sounds.reload.as_deref(), Some("sound/mod/reload.wav"));
    assert_eq!(
        w.sounds.reload_fast.as_deref(),
        Some("sound/mod/reload_fast.wav")
    );
    assert_eq!(w.sounds.spinup.as_deref(), Some("sound/mod/spinup.wav"));
    assert_eq!(w.sounds.spindown.as_deref(), Some("sound/mod/spindown.wav"));
    assert_eq!(w.sounds.switch.as_deref(), Some("sound/mod/switch.wav"));
    assert_eq!(w.sounds.no_ammo.as_deref(), Some("sound/mod/dry.wav"));
    assert_eq!(w.sounds.missile.as_deref(), Some("sound/mod/fly.wav"));
    assert_eq!(w.sounds.missile_fall, vec!["sound/mod/fall.wav".to_owned()]);
    assert_eq!(w.icons.icon.as_deref(), Some("icons/mod_mp40"));
    assert_eq!(w.icons.icon_scale, Some(2.0));
    assert_eq!(
        w.icons.selected_icon.as_deref(),
        Some("icons/mod_mp40_select")
    );
    assert_eq!(w.icons.simple_icon.as_deref(), Some("simpleicons/mod_mp40"));
    assert_eq!(w.icons.simple_icon_scale, Some([2.0, 1.0]));
    assert_eq!(w.icons.card_icon.as_deref(), Some("gfx/limbo/mod_card"));
    assert_eq!(w.icons.card_scale, Some([1.0, 1.0]));
    assert_eq!(w.icons.card_point_s, Some([0.0, 1.0]));
    assert_eq!(w.icons.card_point_t, Some([0.625, 0.75]));
}

#[test]
fn parses_counted_sounds_quoted_paths_unknown_blocks_and_malformed_optional_fields() {
    let script = r#"weaponDef
        {
            server {
                customNested {
                    depth 2 "ignored"
            }
        }
        client{
            unknownFlag
            unknownVec 1 2 3
            unknownBlock header {
                nested { a b c }
            }
            flashSound          2 "sound/mod/fire"
            flashSound          "sound/mod/extra fire.wav"
            flashEchoSound      2 "sound/mod/echo_"
            lastShotSound       9 "sound/mod/last_"
            missileFallSound    3 "sound/weapons/artillery/artillery_fly_"
            reloadSound         "sound/mod/custom reload.wav"
            flashDlightColor    1.0 bad 0.2
            weaponIconScale     not_a_number
            weaponIcon          "icons/mod_custom"
            weaponSelectedIcon  "icons/mod_custom_sel"
            modModel 6          "models/out_of_range.md3"
            modModel 0          "models/valid_mod.md3"
            firstPerson {
                model           "models/weapons2/mod/v_mod.md3"
                flashScale      bogus
                ejectBrassOffset 1 2
                weaponLink {
                    part 12 {
                        tag     "tag_bad"
                        model   "models/bad.md3"
                    }
                    unexpectedKey "ignored"
                    part 0 {
                        tag     "tag_barrel"
                        model   "models/weapons2/mod/v_barrel.md3"
                    }
                }
            }
            thirdPerson "not_a_block"
        }
    }"#;
    let parsed = WeaponFile::parse_with_diagnostics(script).unwrap();
    let w = &parsed.file;
    assert_eq!(
        w.sounds.flash,
        vec![
            "sound/mod/fire1.wav".to_owned(),
            "sound/mod/fire2.wav".to_owned(),
            "sound/mod/extra fire.wav".to_owned(),
        ]
    );
    assert_eq!(
        w.sounds.flash_echo,
        vec![
            "sound/mod/echo_1.wav".to_owned(),
            "sound/mod/echo_2.wav".to_owned(),
        ]
    );
    assert_eq!(w.sounds.last_shot.len(), MAX_WEAPON_SOUNDS);
    assert_eq!(w.sounds.last_shot[0], "sound/mod/last_1.wav");
    assert_eq!(w.sounds.last_shot[4], "sound/mod/last_5.wav");
    assert_eq!(
        w.sounds.missile_fall,
        vec![
            "sound/weapons/artillery/artillery_fly_1.wav".to_owned(),
            "sound/weapons/artillery/artillery_fly_2.wav".to_owned(),
            "sound/weapons/artillery/artillery_fly_3.wav".to_owned(),
        ]
    );
    assert_eq!(
        w.sounds.reload.as_deref(),
        Some("sound/mod/custom reload.wav")
    );
    assert_eq!(w.flash_dlight_color, None);
    assert_eq!(w.icons.icon_scale, None);
    assert_eq!(w.icons.icon.as_deref(), Some("icons/mod_custom"));
    assert_eq!(
        w.icons.selected_icon.as_deref(),
        Some("icons/mod_custom_sel")
    );
    assert_eq!(w.mod_models[0].as_deref(), Some("models/valid_mod.md3"));
    assert_eq!(
        w.first_person.model.as_deref(),
        Some("models/weapons2/mod/v_mod.md3")
    );
    assert_eq!(w.first_person.flash_scale, None);
    assert_eq!(w.first_person.eject_brass_offset, None);
    assert_eq!(w.first_person.parts.len(), 1);
    assert_eq!(w.first_person.parts[0].index, 0);
    assert_eq!(w.first_person.parts[0].tag, "tag_barrel");
    assert_eq!(
        w.first_person.parts[0].model,
        "models/weapons2/mod/v_barrel.md3"
    );
    assert_eq!(w.third_person.model, None);
    assert!(
        parsed.diagnostics.len() >= 7,
        "expected diagnostics for clamped count and malformed optional fields, got {:?}",
        parsed.diagnostics
    );
}

const CFG: &str = "newfmt\n// header\n0 1 20 1 0 0 0 // IDLE1\n0 1 20 1 0 0 0\n1 3 20 2 1 0 0\n1 3 20 2 0 0 0\n1 3 20 2 0 0 0\n7 5 20 0 0 0 0\n12 4 16 0 0 0 0\n17 48 20 1 3 0 4\n";

#[test]
fn parses_weapon_config_bits() {
    let anims = parse_weapon_config(CFG).unwrap();
    assert_eq!(anims.len(), 8);
    assert_eq!(anims[weap_anim::RAISE].first_frame, 12);
    assert_eq!(anims[weap_anim::RAISE].frame_lerp_ms, 62);
    assert_eq!(anims[weap_anim::ATTACK1].loop_frames, 2);
    assert!(anims[weap_anim::RELOAD1].animates_part(0));
    assert!(anims[weap_anim::RELOAD1].animates_part(1));
    assert!(anims[weap_anim::RELOAD1].hides_part(2));
    assert!(!anims[weap_anim::RELOAD1].hides_part(0));
    assert!(parse_weapon_config("bogus 1 2").is_err());
}

#[test]
fn part_frames_offset_by_earlier_animated_sequences() {
    let anims = parse_weapon_config(CFG).unwrap();
    // Part 0 animates in ATTACK1 (3 frames) and RELOAD1.
    assert_eq!(part_frame(&anims, weap_anim::ATTACK1, 0, 2), 1);
    assert_eq!(part_frame(&anims, weap_anim::RELOAD1, 0, 20), 3 + 3);
    assert_eq!(part_frame(&anims, weap_anim::RELOAD1, 1, 20), 3);
    assert_eq!(part_frame(&anims, weap_anim::IDLE1, 0, 0), 0);
}

#[test]
fn lerp_frame_plays_and_holds_last_frame() {
    let anims = parse_weapon_config(CFG).unwrap();
    let mut lf = WeapLerpFrame::default();
    lf.run(&anims, weap_anim::RAISE as i32, 1000);
    assert_eq!(lf.frame, 12);
    for t in (1000..2000).step_by(16) {
        lf.run(&anims, weap_anim::RAISE as i32, t);
        assert!((12..16).contains(&lf.frame));
        assert!((0.0..=1.0).contains(&lf.backlerp));
    }
    assert_eq!(lf.frame, 15);
    // Switching animation (toggle bit) starts the new sequence.
    let reload = weap_anim::RELOAD1 as i32 | WEAP_TOGGLEBIT;
    for t in (2000..2400).step_by(16) {
        lf.run(&anims, reload, t);
    }
    assert!((17..17 + 48).contains(&lf.frame));
    // No animations: rest pose.
    lf.run(&[], 0, 3000);
    assert_eq!(lf.frame, 0);
}

#[test]
fn parses_missile_metadata_and_surface_sound_tables() {
    let script = r#"weaponDef {
            client {
                missileModel        "models/multiplayer/satchel/satchel_world.md3"
            missileAlliedSkin   "models/multiplayer/satchel/satchel_allied.skin"
            missileAxisSkin     "models/multiplayer/satchel/satchel_axis.skin"
            missileTrailFunc    "GrenadeTrail"
            missileDlight       200
            missileDlightColor  0.75 0.3 0.0
            impactSoundRange    800
            impactSoundVolume   64
            missileBouncingSound {
                default 2 "sound/weapons/grenade/bounce_hard"
                wood    "sound/custom/wood_bounce.wav"
                gravel  2 "sound/custom/gravel_bounce_"
                bogusSurface "sound/ignored.wav"
            }
            impactSound {
                default 2 "sound/weapons/impact/stone"
                far     "sound/weapons/rocket/rocket_expl_far.wav"
                metal   "sound/custom/metal_hit.wav"
                water   "sound/weapons/grenade/gren_expl_water.wav"
                flesh   "sound/custom/flesh_hit.wav"
            }
        }
    }"#;
    let parsed = WeaponFile::parse_with_diagnostics(script).unwrap();
    let w = &parsed.file;
    assert_eq!(
        w.missile_allied_skin.as_deref(),
        Some("models/multiplayer/satchel/satchel_allied.skin")
    );
    assert_eq!(
        w.missile_axis_skin.as_deref(),
        Some("models/multiplayer/satchel/satchel_axis.skin")
    );
    assert_eq!(w.missile_trail_func.as_deref(), Some("GrenadeTrail"));
    assert_eq!(w.missile_dlight, Some(200.0));
    assert_eq!(w.missile_dlight_color, Some([0.75, 0.3, 0.0]));
    assert_eq!(w.sounds.impact_range, Some(800));
    assert_eq!(w.sounds.impact_volume, Some(64));
    assert_eq!(
        &w.sounds.missile_bouncing[SoundSurface::Default.as_index()][..],
        &[
            "sound/weapons/grenade/bounce_hard1.wav".to_owned(),
            "sound/weapons/grenade/bounce_hard2.wav".to_owned(),
        ]
    );
    assert_eq!(
        &w.sounds.missile_bouncing[SoundSurface::Wood.as_index()][..],
        &["sound/custom/wood_bounce.wav".to_owned()]
    );
    assert_eq!(
        &w.sounds.missile_bouncing[SoundSurface::Gravel.as_index()][..],
        &[
            "sound/custom/gravel_bounce_1.wav".to_owned(),
            "sound/custom/gravel_bounce_2.wav".to_owned(),
        ]
    );
    assert_eq!(
        w.sounds.impact_sounds(SoundSurface::Default),
        &[
            "sound/weapons/impact/stone1.wav".to_owned(),
            "sound/weapons/impact/stone2.wav".to_owned(),
        ]
    );
    assert_eq!(
        w.sounds.impact_sounds(SoundSurface::Far),
        &["sound/weapons/rocket/rocket_expl_far.wav".to_owned()]
    );
    assert_eq!(
        w.sounds.impact_sounds(SoundSurface::Metal),
        &["sound/custom/metal_hit.wav".to_owned()]
    );
    assert_eq!(
        w.sounds.impact_sounds(SoundSurface::Water),
        &["sound/weapons/grenade/gren_expl_water.wav".to_owned()]
    );
    assert_eq!(
        w.sounds.impact_sounds(SoundSurface::Flesh),
        &["sound/custom/flesh_hit.wav".to_owned()]
    );
    assert_eq!(parsed.diagnostics.len(), 1);
    assert!(parsed.diagnostics[0].message.contains("bogusSurface"));
}

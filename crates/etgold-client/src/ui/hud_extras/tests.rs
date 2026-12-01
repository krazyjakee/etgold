use etgold_cgame::events::EntityEvent;
use etgold_cgame::{
    CGameState, ClassChargeConfig, PlayerClass as CgClass, SkillCategory, SkillLevelTable, WeaponId,
};
use etgold_net::{EntityState, PlayerState, ProtocolProfile, Snapshot};
use etgold_physics::pmove::{PERS_TEAM, STAT_HEALTH, STAT_PLAYER_CLASS};
use etgold_physics::{EntityFlags, PW_ADRENALINE, weapon_entry};
use glam::Vec3;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::ui::crosshair::fade_alpha;
use crate::ui::hud::HudVitalsGroup;
use crate::ui::hud_layout::HudLayout;
use crate::ui::state::UiScreen;
use crate::ui::vfs_assets::UiVfsImages;
use etgold_cgame::bg_public::ET_MISSILE;
use etgold_physics::STAT_SPRINTTIME;

use super::charge::{ChargeBar, ChargeInputs, charge_ability_weapon, charge_bar};
use super::live::{
    ArtilleryHint, artillery_hint, artillery_hint_text, clip_fraction_for, write_sprint_text,
};
use super::nodes::{ExtraText, SkillsRoot};
use super::skills::{SkillBlock, skill_blocks, skill_columns};
use super::*;

fn inputs(class: CgClass, weapon: WeaponId, elapsed_ms: i32) -> ChargeInputs<'static> {
    ChargeInputs {
        ps_class: class,
        info_class: class,
        class_weapon_time: 10_000,
        now_ms: 10_000 + elapsed_ms,
        weapon: weapon.as_i32(),
        e_flags: 0,
        weapons: [0; 2],
        skills: [0; 7],
        skill_table: None,
        charge_times: ClassChargeConfig::default(),
    }
}

#[test]
fn charge_bar_turns_red_below_ability_cost() {
    // Field Ops with artillery: full charge (`chargeTimeCoeff` 1) needed until Signals 2.
    let i = inputs(CgClass::FieldOps, WeaponId::Thompson, 20_000);
    let bar = charge_bar(&i);
    assert!((bar.fraction - 0.5).abs() < 1e-6);
    assert!(!bar.ready);
    assert_eq!(charge_bar_color(&bar), [1.0, 0.1, 0.1, 0.5]);
    // Signals 2 (`SK_FIELDOPS_FIRE_SUPPORT_STAMINA`): 66% suffices.
    let mut i = inputs(CgClass::FieldOps, WeaponId::Thompson, 27_000);
    i.skills[SkillCategory::Signals as usize] = 2;
    let bar = charge_bar(&i);
    assert!(bar.ready && (bar.needle - 0.66).abs() < 1e-6);
    // Ammo packs (`WEAPON_ATTRIBUT_CHARGE_TIME`) only need 25%.
    let bar = charge_bar(&inputs(CgClass::FieldOps, WeaponId::AmmoPack, 10_001));
    assert!(bar.ready && (bar.needle - 0.25).abs() < 1e-6);
    // Medic medpacks: 25% cost.
    let bar = charge_bar(&inputs(CgClass::Medic, WeaponId::Mp40, 45_000 / 5));
    assert!(!bar.ready);
    let bar = charge_bar(&inputs(CgClass::Medic, WeaponId::Mp40, 45_000 / 4));
    assert!(bar.ready);
}

#[test]
fn charge_bar_soldier_and_binoculars() {
    // Soldier with a Panzerfaust: full bar until Heavy Weapons 1.
    let mut i = inputs(CgClass::Soldier, WeaponId::Mp40, 15_000);
    i.weapons[0] = 1 << WeaponId::Panzerfaust.as_i32();
    assert!(!charge_bar(&i).ready);
    i.skills[SkillCategory::HeavyWeapons as usize] = 1;
    assert!(charge_bar(&i).ready);
    // Soldier without a charge weapon: always ready, no needle.
    let bar = charge_bar(&inputs(CgClass::Soldier, WeaponId::Mp40, 1));
    assert!(bar.ready && bar.needle == 0.0);
    // Field Ops looking through binoculars: artillery cost.
    let mut i = inputs(CgClass::FieldOps, WeaponId::Binoculars, 39_000);
    assert!(!charge_bar(&i).ready);
    i.now_ms = i.class_weapon_time + 40_000;
    assert!(charge_bar(&i).ready);
}

#[test]
fn artillery_hint_only_for_field_ops_with_binoculars_up() {
    let zoom = EntityFlags::ZOOMING.bits() as i32;
    let ready = ChargeBar {
        fraction: 1.0,
        needle: 1.0,
        ready: true,
    };
    let half = ChargeBar {
        fraction: 0.25,
        needle: 0.5,
        ready: false,
    };
    assert_eq!(artillery_hint(CgClass::FieldOps, 0, ready), None);
    assert_eq!(artillery_hint(CgClass::CovertOps, zoom, ready), None);
    assert_eq!(
        artillery_hint(CgClass::FieldOps, zoom, ready),
        Some(ArtilleryHint::Ready)
    );
    assert_eq!(
        artillery_hint(CgClass::FieldOps, zoom, half),
        Some(ArtilleryHint::Charging(50))
    );
    let text = artillery_hint_text(ArtilleryHint::Ready, None);
    assert!(text.contains("FIRE FOR EFFECT") && text.contains("FIRE"));
    assert!(artillery_hint_text(ArtilleryHint::Charging(50), None).contains("50%"));
}

#[test]
fn charge_bar_uses_team_charge_times_and_disabled_skills() {
    let mut i = inputs(CgClass::FieldOps, WeaponId::Thompson, 27_000);
    i.skills[SkillCategory::Signals as usize] = 2;
    i.charge_times.fieldops_ms = 30_000;
    let bar = charge_bar(&i);
    assert!((bar.fraction - 0.9).abs() < 1e-6 && bar.ready);
    // The server disabled Signals 2: the coefficient falls back to 1.
    let mut table: SkillLevelTable = [[20, 50, 90, 140]; 7];
    table[SkillCategory::Signals as usize][1] = -1;
    i.skill_table = Some(&table);
    assert!(!charge_bar(&i).ready);
}

#[test]
fn skill_columns_follow_class_and_weapon() {
    assert_eq!(
        skill_columns(CgClass::Medic, WeaponId::Mp40.as_i32(), 0),
        [
            SkillCategory::FirstAid as usize,
            SkillCategory::BattleSense as usize,
            SkillCategory::LightWeapons as usize
        ]
    );
    // Non-soldier on a mounted MG shows Heavy Weapons.
    assert_eq!(
        skill_columns(
            CgClass::Engineer,
            WeaponId::Thompson.as_i32(),
            EntityFlags::MG42_ACTIVE.bits() as i32
        ),
        [
            SkillCategory::ExplosivesAndConstruction as usize,
            SkillCategory::BattleSense as usize,
            SkillCategory::HeavyWeapons as usize
        ]
    );
    assert_eq!(
        skill_columns(CgClass::Soldier, WeaponId::Panzerfaust.as_i32(), 0),
        [
            SkillCategory::HeavyWeapons as usize,
            SkillCategory::BattleSense as usize,
            SkillCategory::LightWeapons as usize
        ]
    );
}

#[test]
fn skill_blocks_honor_upgrade_range() {
    use SkillBlock::{Disabled, Earned, Empty};
    assert_eq!(skill_blocks(2, 0, None), [Earned, Earned, Empty, Empty]);
    let mut table: SkillLevelTable = [[20, 50, 90, 140]; 7];
    table[4][3] = -1;
    assert_eq!(
        skill_blocks(4, 4, Some(&table)),
        [Earned, Earned, Earned, Disabled]
    );
    assert!(!skill_available(&[0, 0, 0, 0, 4, 0, 0], Some(&table), 4, 4));
    assert!(skill_available(&[0, 0, 0, 0, 4, 0, 0], Some(&table), 4, 3));
    assert!(skill_available(&[0; 7], Some(&table), 4, 0));
    assert!(!skill_available(&[4; 7], None, 7, 1));
}

#[test]
fn banner_fades_out_and_leaves_chat() {
    assert_eq!(fade_alpha(0.0, 10_000.0), Some(1.0));
    assert!((fade_alpha(9_900.0, 10_000.0).unwrap() - 0.5).abs() < 1e-6);
    assert_eq!(fade_alpha(10_000.0, 10_000.0), None);
    let mut hud = HudViewModel::default();
    hud.chat_log.push(crate::ui::state::ChatEntry {
        channel: crate::ui::ChatChannel::Global,
        sender: String::new(),
        message: "^3Axis have taken the flag!".into(),
        ttl_secs: 5.0,
    });
    hud.chat_log.push(crate::ui::state::ChatEntry {
        channel: crate::ui::ChatChannel::Global,
        sender: "Hans".into(),
        message: "^3Axis have taken the flag!".into(),
        ttl_secs: 5.0,
    });
    assert!(strip_banner_chat(&mut hud, "^3Axis have taken the flag!"));
    assert_eq!(hud.chat_log.len(), 1);
    assert_eq!(hud.chat_log[0].sender, "Hans");
}

fn snapshot(entities: Vec<EntityState>, time: i32) -> Snapshot {
    Snapshot {
        server_time: time,
        message_num: time,
        entities,
        ..Snapshot::default()
    }
}

#[test]
fn mortar_impact_recorded_for_followed_soldier_only() {
    let base = 62;
    let profile = ProtocolProfile::EtLegacy;
    let mut t = MortarTracker::default();
    let set = WeaponId::MortarSet.as_i32();
    t.weapon_changed(set);
    t.now_ms = 1000;
    t.fired(set, -30.0, 45.0, 1000);
    assert_eq!(t.impact_time, -1);
    let impact = |client: i32, number: i32, ev: EntityEvent, density: i32| {
        let mut e = EntityState {
            number,
            e_type: base + ev.as_raw(),
            client_num: client,
            density,
            ..EntityState::default()
        };
        e.pos.tr_base = Vec3::new(100.0, 200.0, 0.0);
        e
    };
    // Another soldier's shell is ignored.
    t.now_ms = 3000;
    t.scan_snapshot(
        &snapshot(vec![impact(5, 100, EntityEvent::MortarImpact, 0)], 3000),
        profile,
        2,
        1,
    );
    assert_eq!(t.impact_time, -1);
    t.scan_snapshot(
        &snapshot(vec![impact(2, 101, EntityEvent::MortarMiss, 1)], 3050),
        profile,
        2,
        1,
    );
    assert_eq!(t.impact_time, 3000);
    assert!(t.impact_out_of_map);
    let m = t.impact_marker().expect("marker while set");
    assert_eq!(m.pos, Vec3::new(100.0, 200.0, 0.0));
    assert!((m.fire_yaw - 45.0).abs() < 1e-6);
    // Lifting the mortar hides the marker; switching resets the impact memory.
    t.weapon_changed(WeaponId::Mortar.as_i32());
    assert!(t.impact_marker().is_none());
    assert_eq!(t.impact_time, -2);
    t.scan_snapshot(
        &snapshot(vec![impact(2, 102, EntityEvent::MortarImpact, 0)], 3100),
        profile,
        2,
        1,
    );
    assert_eq!(t.impact_time, -2);
}

#[test]
fn mortar_reticle_markers_fade() {
    let mut t = MortarTracker::default();
    let set = WeaponId::MortarSet.as_i32();
    t.weapon_changed(set);
    t.fired(set, -20.0, 90.0, 1000);
    t.now_ms = 2000;
    let m = t.reticle_markers();
    assert_eq!(m.last_fire, Some((-20.0, 90.0, 1.0)));
    t.now_ms = 1000 + 5000 + 1500;
    assert!((t.reticle_markers().last_fire.unwrap().2 - 0.5).abs() < 1e-6);
    t.now_ms = 1000 + 8000;
    assert!(t.reticle_markers().last_fire.is_none());

    // Team artillery request north of the player.
    let mut e = EntityState {
        number: 300,
        e_type: ET_MISSILE,
        weapon: WeaponId::Artillery.as_i32(),
        other_entity_num2: 1,
        team_num: 2,
        client_num: 7,
        ..EntityState::default()
    };
    e.pos.tr_base = Vec3::new(0.0, 500.0, 0.0);
    t.now_ms = 10_000;
    t.scan_snapshot(&snapshot(vec![e], 10_000), ProtocolProfile::EtLegacy, 2, 2);
    let reqs = t.reticle_markers().requests;
    assert_eq!(reqs.len(), 1);
    assert!((reqs[0].0 - 90.0).abs() < 1e-3 && reqs[0].1 == 1.0);
    // Enemy-team markers are not requests.
    e.team_num = 1;
    e.client_num = 8;
    t.scan_snapshot(&snapshot(vec![e], 10_050), ProtocolProfile::EtLegacy, 2, 2);
    assert_eq!(t.reticle_markers().requests.len(), 1);
    t.now_ms = 10_000 + 30_000;
    assert!(t.reticle_markers().requests.is_empty());
}

#[test]
fn fire_event_detected_from_playerstate_ring() {
    let mut t = MortarTracker::default();
    let set = WeaponId::MortarSet.as_i32();
    t.weapon_changed(set);
    let mut ps = PlayerState {
        client_num: 2,
        weapon: set,
        event_sequence: 4,
        ..PlayerState::default()
    };
    t.scan_player_events(&ps, ProtocolProfile::EtLegacy, (-10.0, 30.0));
    assert_eq!(t.impact_time, -2);
    ps.events[4 & 3] = EntityEvent::FireWeapon.as_raw();
    ps.event_sequence = 5;
    t.now_ms = 777;
    t.scan_player_events(&ps, ProtocolProfile::EtLegacy, (-10.0, 30.0));
    assert_eq!(t.impact_time, -1);
    assert_eq!(t.fired_time, 777);
    assert_eq!(t.fire_angles, (-10.0, 30.0));
}

#[test]
fn clip_fraction_counts_akimbo_and_skips_non_clip_weapons() {
    let mut ps = PlayerState {
        weapon: WeaponId::Mp40.as_i32(),
        ..PlayerState::default()
    };
    let idx = weapon_entry(ps.weapon).clip_index as usize;
    ps.ammoclip[idx] = 15;
    assert!((clip_fraction(&ps).unwrap() - 0.5).abs() < 1e-6);
    ps.weapon = WeaponId::Knife.as_i32();
    assert!(clip_fraction(&ps).is_none());
    ps.weapon = WeaponId::AkimboColt.as_i32();
    let wd = weapon_entry(ps.weapon);
    ps.ammoclip[wd.clip_index as usize] = 8;
    ps.ammoclip[weapon_entry(wd.akimbo_side_arm).clip_index as usize] = 8;
    assert!((clip_fraction(&ps).unwrap() - 16.0 / (2.0 * wd.max_clip as f32)).abs() < 1e-6);
}

#[test]
fn plugin_routes_banner_and_draws_skill_columns() {
    let mut app = App::new();
    app.add_plugins(bevy::state::app::StatesPlugin)
        .init_state::<UiScreen>()
        .init_resource::<Time>()
        .init_resource::<CvarStore>()
        .init_resource::<HudViewModel>()
        .init_resource::<HudLayout>()
        .init_resource::<UiVfsImages>()
        .init_resource::<Assets<Image>>()
        .init_resource::<ClientGameSession>()
        .init_resource::<LiveFrame>()
        .add_plugins(HudExtrasPlugin);
    app.world_mut()
        .spawn((crate::ui::hud::HudRoot, Node::default()))
        .with_children(|r| {
            r.spawn((HudVitalsGroup, Node::default()));
        });
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::InGame);
    app.update();

    // A live medic with First Aid 2 receives a `bp` banner.
    {
        let world = app.world_mut();
        let mut session = world.resource_mut::<ClientGameSession>();
        let mut snap = Snapshot {
            server_time: 1000,
            message_num: 1,
            valid: true,
            ..Snapshot::default()
        };
        snap.player_state.client_num = 0;
        snap.player_state.stats[STAT_HEALTH] = 100;
        snap.player_state.stats[STAT_PLAYER_CLASS] = 1;
        snap.player_state.persistant[PERS_TEAM] = 2;
        session.cgame.interpolator.push_snapshot(snap);
        session.cgame.interpolator.advance_time(1000);
        let mut info = etgold_cgame::PlayerInfo::parse_configstring(0, "\\n\\Medic\\t\\2\\c\\1")
            .expect("player info");
        info.skill_levels[SkillCategory::FirstAid as usize] = 2;
        session.cgame.state.players.insert(0, info);
        let mut frame = world.resource_mut::<LiveFrame>();
        frame.active = true;
        frame.cg_time_ms = 1000;
        frame.output.alerts.push(etgold_cgame::CGameHudAlert {
            channel: etgold_cgame::HudAlertChannel::Banner,
            message: "^3Banner!".into(),
            team: None,
            duration_ms: 10_000,
            icon: None,
        });
        world
            .resource_mut::<HudViewModel>()
            .chat_log
            .push(crate::ui::state::ChatEntry {
                channel: crate::ui::ChatChannel::Global,
                sender: String::new(),
                message: "^3Banner!".into(),
                ttl_secs: 5.0,
            });
    }
    app.update();
    let world = app.world_mut();
    assert_eq!(world.resource::<BannerPrint>().text, "^3Banner!");
    assert!(world.resource::<HudViewModel>().chat_log.is_empty());
    let state = world.resource::<HudExtrasState>().clone();
    assert!(state.player_hud);
    let cols = state.skills.expect("skill columns");
    assert_eq!(cols[0].skill, SkillCategory::FirstAid as usize);
    assert_eq!(
        cols[0].blocks,
        [
            SkillBlock::Earned,
            SkillBlock::Earned,
            SkillBlock::Empty,
            SkillBlock::Empty
        ]
    );
    let mut q = world.query::<(&ExtraText, &Node)>();
    let banner = q
        .iter(world)
        .find(|(k, _)| **k == ExtraText::Banner)
        .map(|(_, n)| n.display);
    assert_eq!(banner, Some(Display::Flex));
    let mut roots = world.query_filtered::<&Node, With<SkillsRoot>>();
    assert!(roots.iter(world).all(|n| n.display == Display::Flex));
}

#[test]
fn rank_mini_names_match_bg_misc() {
    assert_eq!(RANK_MINI_NAMES[0][0], "Stz");
    assert_eq!(RANK_MINI_NAMES[1][10], "Gen");
    assert_eq!(RANK_MINI_NAMES[1][7], "Cnl");
}

#[test]
fn mortar_impact_uses_origin2_and_mortar_miss_uses_tr_base() {
    // EV_MORTAR_IMPACT puts shooter origin in `pos.tr_base` and landing point in
    // `origin2`; EV_MORTAR_MISS keeps the miss position in `pos.tr_base`.
    let base = 62;
    let profile = ProtocolProfile::EtLegacy;
    let mut t = MortarTracker::default();
    let set = WeaponId::MortarSet.as_i32();
    t.weapon_changed(set);
    t.fired(set, -25.0, 90.0, 1000);
    t.now_ms = 2500;

    let mut hit = EntityState {
        number: 201,
        e_type: base + EntityEvent::MortarImpact.as_raw(),
        client_num: 3,
        origin2: Vec3::new(1500.0, -400.0, 64.0),
        ..EntityState::default()
    };
    hit.pos.tr_base = Vec3::new(10.0, 20.0, 30.0);
    t.scan_snapshot(&snapshot(vec![hit], 2500), profile, 3, 2);
    assert_eq!(t.impact_pos, Vec3::new(1500.0, -400.0, 64.0));
    assert!(!t.impact_out_of_map);

    let mut miss = EntityState {
        number: 202,
        e_type: base + EntityEvent::MortarMiss.as_raw(),
        client_num: 3,
        density: 1,
        origin2: Vec3::new(9999.0, 9999.0, 9999.0),
        ..EntityState::default()
    };
    miss.pos.tr_base = Vec3::new(-300.0, 600.0, 128.0);
    t.now_ms = 4000;
    t.scan_snapshot(&snapshot(vec![miss], 4000), profile, 3, 2);
    assert_eq!(t.impact_pos, Vec3::new(-300.0, 600.0, 128.0));
    assert!(t.impact_out_of_map);
}

#[test]
fn adrenaline_uses_slot_11_and_mortar_alt_weapons_map_correctly() {
    // `etgold_physics::PW_ADRENALINE` is slot 11 (not stale 12).
    assert_eq!(PW_ADRENALINE, 11);
    let mut ps = PlayerState::default();
    ps.stats[STAT_SPRINTTIME] = 10_000; // 50% sprint
    // Stale slot 12 must not trigger adrenaline countdown.
    ps.powerups[12] = 25_000;
    let mut text = String::new();
    write_sprint_text(&mut text, &ps, 10_000);
    assert_eq!(text, "50");

    // Slot 11 > server_time shows remaining adrenaline seconds.
    ps.powerups[12] = 0;
    ps.powerups[PW_ADRENALINE] = 18_500;
    text.clear();
    write_sprint_text(&mut text, &ps, 10_000);
    assert_eq!(text, "8");

    // Expired adrenaline falls back to sprint percentage.
    text.clear();
    write_sprint_text(&mut text, &ps, 18_500);
    assert_eq!(text, "50");

    // Mortar -> MortarSet and Mortar2 -> Mortar2Set (not swapped).
    let mut mortar1 = inputs(CgClass::Soldier, WeaponId::Mp40, 10_000);
    mortar1.weapons[(WeaponId::Mortar.as_i32() >> 5) as usize] =
        1 << (WeaponId::Mortar.as_i32() & 31);
    assert_eq!(charge_ability_weapon(&mortar1), Some(WeaponId::MortarSet));

    let mut mortar2 = inputs(CgClass::Soldier, WeaponId::Mp40, 10_000);
    mortar2.weapons[(WeaponId::Mortar2.as_i32() >> 5) as usize] =
        1 << (WeaponId::Mortar2.as_i32() & 31);
    assert_eq!(charge_ability_weapon(&mortar2), Some(WeaponId::Mortar2Set));
}

#[test]
fn clip_fraction_for_scales_riflenade_by_engineer_skill_and_handles_akimbo() {
    // rifle grenade capacity scales from 5 (Eng lv 0) to 9 (Eng lv >= 1).
    let mut gs = CGameState::new();
    let mut eng =
        etgold_cgame::PlayerInfo::parse_configstring(0, r"\n\Eng\t\2\c\2").expect("engineer info");
    gs.players.insert(0, eng.clone());
    let mut ps = PlayerState {
        client_num: 0,
        weapon: WeaponId::Gpg40.as_i32(),
        ..PlayerState::default()
    };
    ps.ammo[WeaponId::Gpg40.as_i32() as usize] = 3;
    assert!((clip_fraction_for(&ps, &gs, None).unwrap() - 3.0 / 5.0).abs() < 1e-6);

    eng.skill_levels[SkillCategory::ExplosivesAndConstruction as usize] = 1;
    gs.players.insert(0, eng);
    assert!((clip_fraction_for(&ps, &gs, None).unwrap() - 3.0 / 9.0).abs() < 1e-6);

    // Unequal akimbo magazines sum both slots (`35` + `7`).
    ps.weapon = WeaponId::AkimboColt.as_i32();
    ps.ammoclip[35] = 4;
    ps.ammoclip[7] = 6;
    assert!((clip_fraction_for(&ps, &gs, None).unwrap() - 10.0 / 16.0).abs() < 1e-6);
}

#[test]
fn spectated_mortar_initializes_mounted_angles_from_snap_viewangles() {
    // while spectating a deployed mortar (`cg.clientNum != cg.snap->ps.clientNum`),
    // `mountedWeaponAngles` initializes once from `snap.viewangles` (mod 360) and stays
    // anchored for traverse bounds until leaving the set mortar or switching target.
    let mut tracker = MortarTracker::default();
    let first =
        tracker.resolve_mounted_angles(true, 4, true, Vec3::ZERO, Vec3::new(-45.0, 120.0, 0.0));
    assert_eq!(first, Some((315.0, 120.0)));

    // Subsequent aim sweeps keep the anchored mounted angles.
    let second =
        tracker.resolve_mounted_angles(true, 4, true, Vec3::ZERO, Vec3::new(-60.0, 145.0, 0.0));
    assert_eq!(second, Some((315.0, 120.0)));

    // Switching to another spectated mortar player re-anchors from their viewangles.
    let other =
        tracker.resolve_mounted_angles(true, 7, true, Vec3::ZERO, Vec3::new(-30.0, -20.0, 0.0));
    assert_eq!(other, Some((330.0, 340.0)));

    // Leaving set mortar clears the anchor.
    assert_eq!(
        tracker.resolve_mounted_angles(true, 7, false, Vec3::ZERO, Vec3::ZERO),
        None
    );

    // Local player reads predicted `pmext.mounted_weapon_angles` directly.
    let local = tracker.resolve_mounted_angles(
        false,
        0,
        true,
        Vec3::new(320.0, 90.0, 0.0),
        Vec3::new(-50.0, 100.0, 0.0),
    );
    assert_eq!(local, Some((320.0, 90.0)));
}

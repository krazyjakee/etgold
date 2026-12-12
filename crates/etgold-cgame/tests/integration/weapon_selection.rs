//! Client weapon selection: weapon banks with and without
//! `cg_weapBankCollisions`, `weapnext` / `weapprev` cycling that skips empty weapons, `weapalt`,
//! `weaplastused`, no-ammo auto-switch and `cg_uinfo`.

use std::collections::BTreeMap;

use etgold_cgame::events::EntityEvent;
use etgold_cgame::weapons::{
    DEFAULT_NO_AMMO_SOUND, WeaponId, WeaponSelectContext, WeaponSelection,
    mortar_crouch_eye_in_water,
};
use etgold_cgame::{CGameAudioEvent, CGameFrameInput, CGameRuntime, CHAN_AUTO, CHAN_WEAPON};
use etgold_cvar::CmdArgs;
use etgold_net::{PlayerState, Snapshot};
use etgold_physics::{
    CONTENTS_WATER, ClipMap, ENTITYNUM_NONE, HOLDBREATHTIME, PERS_TEAM, PRONEDELAY_JUMP,
    PmoveWorld, STAT_AIRLEFT, STAT_HEALTH, TraceResult, weapon_entry,
};
use glam::Vec3;

const AXIS: i16 = 1;
const ALLIES: i16 = 2;

fn player(team: i16, weapons: &[WeaponId], current: WeaponId) -> PlayerState {
    let mut ps = PlayerState::default();
    ps.stats[STAT_HEALTH] = 100;
    ps.persistant[PERS_TEAM] = team;
    for w in weapons {
        give(&mut ps, *w);
    }
    ps.weapon = current.as_i32();
    ps
}

fn give(ps: &mut PlayerState, w: WeaponId) {
    let n = w.as_i32();
    ps.weapons[(n >> 5) as usize] |= 1 << (n & 31);
    let e = weapon_entry(n);
    ps.ammo[e.ammo_index as usize] = 30;
    ps.ammoclip[e.clip_index as usize] = 10;
}

fn empty(ps: &mut PlayerState, w: WeaponId) {
    let e = weapon_entry(w.as_i32());
    ps.ammo[e.ammo_index as usize] = 0;
    ps.ammoclip[e.clip_index as usize] = 0;
}

fn ctx(ps: &PlayerState, time: i32) -> WeaponSelectContext<'_> {
    WeaponSelectContext {
        ps,
        snap_ps: ps,
        time,
        silenced_side_arm: 0,
        zoomed_binoc: false,
        water_level: 0,
        pronedelay: 0,
        crouch_eye_in_water: false,
    }
}

/// Run `f` against `ps` at `*time`, then let the server catch up (`ps.weapon` follows the
/// selection) and advance past `cg_weaponCycleDelay`.
fn step(
    sel: &mut WeaponSelection,
    ps: &mut PlayerState,
    time: &mut i32,
    f: impl FnOnce(&mut WeaponSelection, &WeaponSelectContext<'_>, &mut Vec<String>),
) -> (WeaponId, Vec<String>) {
    let mut console = Vec::new();
    {
        let c = ctx(ps, *time);
        f(sel, &c, &mut console);
    }
    ps.weapon = sel.weapon_select;
    *time += 200;
    (sel.selected(), console)
}

fn selection(current: WeaponId) -> WeaponSelection {
    let mut sel = WeaponSelection::default();
    sel.weapon_select = current.as_i32();
    sel
}

#[test]
fn weapon_banks_unroll_smg_collisions_when_disabled() {
    use WeaponId as W;
    let mut ps = player(
        AXIS,
        &[
            W::Knife,
            W::Luger,
            W::Mp40,
            W::MobileMg42,
            W::GrenadeLauncher,
        ],
        W::Luger,
    );
    let mut sel = selection(W::Luger);
    assert!(
        !sel.config.weap_bank_collisions,
        "cg_weapBankCollisions defaults to 0"
    );
    let mut t = 1000;

    // Soldier with an SMG and a heavy weapon: bank 2 is the SMG, bank 3 the heavy weapon.
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 3, con)
    });
    assert_eq!(w, W::MobileMg42);
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 2, con)
    });
    assert_eq!(w, W::Mp40);
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 1, con)
    });
    assert_eq!(w, W::Knife);

    // Covert Ops carrying both SMGs: bank 2 is the own team's, bank 3 the enemy's.
    let mut ps = player(ALLIES, &[W::Knife, W::Colt, W::Thompson, W::Mp40], W::Colt);
    let mut sel = selection(W::Colt);
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 2, con)
    });
    assert_eq!(w, W::Thompson);
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 3, con)
    });
    assert_eq!(w, W::Mp40);
}

#[test]
fn weapon_banks_cycle_with_collisions_enabled_and_skip_empty_weapons() {
    use WeaponId as W;
    let mut ps = player(
        AXIS,
        &[
            W::Knife,
            W::Luger,
            W::Mp40,
            W::MobileMg42,
            W::GrenadeLauncher,
        ],
        W::Luger,
    );
    let mut sel = selection(W::Luger);
    sel.config.weap_bank_collisions = true;
    let mut t = 1000;

    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 3, con)
    });
    assert_eq!(w, W::Mp40, "first weapon of bank 3");
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 3, con)
    });
    assert_eq!(w, W::MobileMg42, "pressing the bank again cycles inside it");
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 3, con)
    });
    assert_eq!(w, W::Mp40, "and wraps around");
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 2, con)
    });
    assert_eq!(w, W::Luger);

    // An empty MP40 is skipped.
    empty(&mut ps, W::Mp40);
    let mut sel = selection(W::Luger);
    sel.config.weap_bank_collisions = true;
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 3, con)
    });
    assert_eq!(w, W::MobileMg42);

    // Bank keys are rate limited by cg_weaponCycleDelay.
    let c = ctx(&ps, t - 200 + 50);
    let before = sel.weapon_select;
    sel.weapon_bank(&c, 1, &mut Vec::new());
    assert_eq!(sel.weapon_select, before);
}

#[test]
fn weapnext_and_weapprev_cycle_banks_skipping_unusable_weapons() {
    use WeaponId as W;
    let mut ps = player(
        AXIS,
        &[
            W::Knife,
            W::Luger,
            W::Mp40,
            W::MobileMg42,
            W::GrenadeLauncher,
        ],
        W::Knife,
    );
    let mut sel = selection(W::Knife);
    let mut t = 1000;
    let next = |sel: &mut WeaponSelection, ps: &mut PlayerState, t: &mut i32| {
        step(sel, ps, t, |s, c, con| s.next_weapon(c, con)).0
    };
    assert_eq!(next(&mut sel, &mut ps, &mut t), W::Luger);
    assert_eq!(next(&mut sel, &mut ps, &mut t), W::Mp40);
    assert_eq!(next(&mut sel, &mut ps, &mut t), W::MobileMg42);
    assert_eq!(next(&mut sel, &mut ps, &mut t), W::GrenadeLauncher);

    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| s.prev_weapon(c, con));
    assert_eq!(w, W::MobileMg42);

    // Out of grenades: weapnext from the MG42 skips them and wraps to the next usable bank.
    empty(&mut ps, W::GrenadeLauncher);
    let w = next(&mut sel, &mut ps, &mut t);
    assert_ne!(w, W::GrenadeLauncher);
    assert!(matches!(w, W::Knife | W::Luger), "{w:?}");
}

#[test]
fn weapalt_attaches_the_rifle_grenade_and_optionally_reloads() {
    use WeaponId as W;
    // Allied Engineer M1 Garand (`WP_CARBINE`) with its M7 rifle grenade.
    let mut ps = player(ALLIES, &[W::Knife, W::Colt, W::Carbine, W::M7], W::Carbine);
    let mut sel = selection(W::Carbine);
    let mut t = 1000;
    let (w, console) = step(&mut sel, &mut ps, &mut t, |s, c, con| s.alt_weapon(c, con));
    assert_eq!(w, W::M7);
    assert!(console.is_empty());
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| s.alt_weapon(c, con));
    assert_eq!(w, W::Carbine, "weapalt toggles back");

    // An SMG has no alternate: with cg_weapaltReloads it reloads instead.
    let mut ps = player(AXIS, &[W::Knife, W::Luger, W::Mp40], W::Mp40);
    let mut sel = selection(W::Mp40);
    let (w, console) = step(&mut sel, &mut ps, &mut t, |s, c, con| s.alt_weapon(c, con));
    assert_eq!(w, W::Mp40);
    assert!(console.is_empty(), "cg_weapaltReloads 0");
    sel.config.weapalt_reloads = true;
    let (_, console) = step(&mut sel, &mut ps, &mut t, |s, c, con| s.alt_weapon(c, con));
    assert_eq!(console, ["+reload", "-reload"]);

    // Binoculars: weapalt starts a delayed +zoom.
    let mut ps = player(AXIS, &[W::Knife, W::Binoculars], W::Binoculars);
    let mut sel = selection(W::Binoculars);
    let (_, console) = step(&mut sel, &mut ps, &mut t, |s, c, con| s.alt_weapon(c, con));
    assert!(console.is_empty());
    let mut console = Vec::new();
    sel.update(&ctx(&ps, t + 400), &mut console);
    assert_eq!(console, ["+zoom"]);
}

#[test]
fn weaplastused_switches_back_to_the_previous_weapon() {
    use WeaponId as W;
    let mut ps = player(AXIS, &[W::Knife, W::Luger, W::Mp40], W::Mp40);
    let mut sel = selection(W::Mp40);
    let mut t = 1000;
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 2, con)
    });
    assert_eq!(w, W::Luger);
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.last_weapon_used(c, con)
    });
    assert_eq!(w, W::Mp40);
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.last_weapon_used(c, con)
    });
    assert_eq!(w, W::Luger);
}

#[test]
fn no_ammo_auto_switch() {
    use WeaponId as W;
    let mut ps = player(
        AXIS,
        &[W::Knife, W::Luger, W::Mp40, W::GrenadeLauncher],
        W::Mp40,
    );
    empty(&mut ps, W::Mp40);
    let mut sel = selection(W::Mp40);
    let mut console = Vec::new();
    sel.on_player_event(
        &ctx(&ps, 1000),
        EntityEvent::NoAmmo,
        ps.weapon,
        &mut console,
    );
    assert_eq!(sel.selected(), W::Luger, "rifle/SMG bank empty -> pistol");

    // cg_noAmmoAutoSwitch 0 keeps the empty SMG.
    let mut sel = selection(W::Mp40);
    sel.config.no_ammo_auto_switch = false;
    sel.on_player_event(
        &ctx(&ps, 1000),
        EntityEvent::NoAmmo,
        ps.weapon,
        &mut console,
    );
    assert_eq!(sel.selected(), W::Mp40);

    // Thrown / one-shot weapons always switch: dynamite -> pliers.
    let mut ps = player(
        AXIS,
        &[W::Knife, W::Luger, W::Pliers, W::Dynamite],
        W::Dynamite,
    );
    let mut sel = selection(W::Dynamite);
    sel.config.no_ammo_auto_switch = false;
    sel.on_player_event(
        &ctx(&ps, 1000),
        EntityEvent::NoAmmo,
        ps.weapon,
        &mut console,
    );
    assert_eq!(sel.selected(), W::Pliers);

    // A spent rifle grenade returns to its rifle.
    ps = player(ALLIES, &[W::Knife, W::Colt, W::Carbine, W::M7], W::M7);
    empty(&mut ps, W::M7);
    let mut sel = selection(W::M7);
    sel.on_player_event(
        &ctx(&ps, 1000),
        EntityEvent::NoAmmo,
        ps.weapon,
        &mut console,
    );
    assert_eq!(sel.selected(), W::Carbine);
}

#[test]
fn cg_uinfo_tracks_client_flag_cvars() {
    let mut rt = CGameRuntime::default();
    let mut cvars: BTreeMap<String, String> = BTreeMap::new();
    let update = |rt: &mut CGameRuntime, cvars: &BTreeMap<String, String>| {
        rt.update_cvars(&|name: &str| cvars.get(name).cloned())
    };
    // Defaults: AUTORELOAD | STATSDUMP (cg_autoAction 4) | AUTOACTIVATE | PREDICTITEMS.
    assert_eq!(update(&mut rt, &cvars).as_deref(), Some("15 0 125"));
    assert_eq!(update(&mut rt, &cvars), None, "unchanged -> not re-sent");
    assert!(rt.prediction.pmove_config.auto_reload);

    cvars.insert("cg_autoReload".into(), "0".into());
    cvars.insert("cl_maxpackets".into(), "100".into());
    assert_eq!(update(&mut rt, &cvars).as_deref(), Some("14 0 100"));
    assert!(!rt.prediction.pmove_config.auto_reload);
}

#[test]
fn runtime_weapon_commands_drive_the_usercmd_weapon() {
    use WeaponId as W;
    let clipmap = ClipMap::empty();
    let mut rt = CGameRuntime::default();
    let ps = player(AXIS, &[W::Knife, W::Luger, W::Mp40], W::Mp40);
    rt.interpolator.push_snapshot(Snapshot {
        server_time: 1000,
        valid: true,
        player_state: ps,
        ..Snapshot::default()
    });
    let frame = |t| CGameFrameInput {
        cg_time_ms: t,
        ..CGameFrameInput::default()
    };
    rt.tick_frame(&clipmap, frame(1000)).expect("frame");
    assert_eq!(
        rt.user_cmd_value().weapon,
        W::Mp40.as_i32() as u8,
        "adopts the server weapon"
    );
    assert_eq!(rt.user_cmd_value().sensitivity, 1.0);

    assert!(rt.weapon_command(&CmdArgs::tokenize("say hi")).is_none());
    rt.tick_frame(&clipmap, frame(1200)).expect("frame");
    let out = rt
        .weapon_command(&CmdArgs::tokenize("weaponbank 2"))
        .expect("owned command");
    assert!(out.console_commands.is_empty());
    assert_eq!(rt.user_cmd_value().weapon, W::Luger.as_i32() as u8);
}

#[test]
fn weapon_bank_cycles_adjacent_eligible_slots_and_restores_last_used() {
    use WeaponId as W;
    // MP40 (slot 0) and Thompson (slot 1) are adjacent at the start of bank 3.
    let mut ps = player(AXIS, &[W::Knife, W::Luger, W::Mp40, W::Thompson], W::Luger);
    let mut sel = selection(W::Luger);
    sel.config.weap_bank_collisions = true;
    let mut t = 1000;

    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 3, con)
    });
    assert_eq!(w, W::Mp40, "first press enters bank 3 at slot 0");
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 3, con)
    });
    assert_eq!(w, W::Thompson, "second press visits adjacent slot 1");
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 3, con)
    });
    assert_eq!(w, W::Mp40, "third press wraps cleanly back to slot 0");
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 3, con)
    });
    assert_eq!(w, W::Thompson);

    // Leaving bank 3 and returning restores the last-used weapon in bank 3 (Thompson).
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 2, con)
    });
    assert_eq!(w, W::Luger);
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 3, con)
    });
    assert_eq!(
        w,
        W::Thompson,
        "restores last-used weapon when re-entering bank 3"
    );
}

#[test]
fn weapon_bank_cycles_two_entry_bank_without_sticking() {
    use WeaponId as W;
    // Bank 7 has exactly two entries: [Landmine, Adrenaline].
    let mut ps = player(
        AXIS,
        &[W::Knife, W::Luger, W::Landmine, W::Adrenaline],
        W::Luger,
    );
    let mut sel = selection(W::Luger);
    let mut t = 1000;

    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 7, con)
    });
    assert_eq!(w, W::Landmine);
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 7, con)
    });
    assert_eq!(w, W::Adrenaline, "must visit second slot of two-entry bank");
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 7, con)
    });
    assert_eq!(w, W::Landmine, "wraps cleanly to first slot");

    // Re-entering bank 7 restores the last-used entry (Adrenaline after one more press).
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 7, con)
    });
    assert_eq!(w, W::Adrenaline);
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 2, con)
    });
    assert_eq!(w, W::Luger);
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 7, con)
    });
    assert_eq!(w, W::Adrenaline);
}

#[test]
fn weapon_bank_cycling_handles_dry_slots_and_disallowed_alternates() {
    use WeaponId as W;
    // Adjacent slots where the middle weapon is dry: MP40 (0) -> skip dry Thompson (1) -> Sten (2).
    let mut ps = player(
        AXIS,
        &[W::Knife, W::Luger, W::Mp40, W::Thompson, W::Sten],
        W::Mp40,
    );
    empty(&mut ps, W::Thompson);
    let mut sel = selection(W::Mp40);
    sel.config.weap_bank_collisions = true;
    let mut t = 1000;

    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 3, con)
    });
    assert_eq!(w, W::Sten, "skips dry Thompson and picks Sten");
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 3, con)
    });
    assert_eq!(w, W::Mp40, "wraps past empty trailing slots to MP40");

    // Disallowed alternate (`cg_weapaltSwitches 0`): holding Kar98, GPG40, and MP40 skips GPG40.
    let mut ps = player(
        AXIS,
        &[W::Knife, W::Luger, W::Mp40, W::Kar98, W::Gpg40],
        W::Kar98,
    );
    let mut sel = selection(W::Kar98);
    sel.config.weap_bank_collisions = true;
    sel.config.weapalt_switches = false;
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 3, con)
    });
    assert_eq!(w, W::Mp40, "disallowed rifle-grenade alternate is skipped");

    // When holding only Kar98 and its disallowed GPG40 alternate, bank 3 stays on Kar98.
    let mut ps = player(AXIS, &[W::Knife, W::Luger, W::Kar98, W::Gpg40], W::Kar98);
    let mut sel = selection(W::Kar98);
    sel.config.weapalt_switches = false;
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 3, con)
    });
    assert_eq!(w, W::Kar98);

    // Dry rifle with allowed alternate (`cg_weapaltSwitches 1`) falls back to the rifle grenade.
    let mut ps = player(AXIS, &[W::Knife, W::Luger, W::Kar98, W::Gpg40], W::Luger);
    empty(&mut ps, W::Kar98);
    let mut sel = selection(W::Luger);
    sel.config.weapalt_switches = true;
    let (w, _) = step(&mut sel, &mut ps, &mut t, |s, c, con| {
        s.weapon_bank(c, 3, con)
    });
    assert_eq!(w, W::Gpg40);
}

fn runtime_with_ps(ps: PlayerState) -> CGameRuntime {
    let clipmap = ClipMap::empty();
    let mut rt = CGameRuntime::default();
    rt.interpolator.push_snapshot(Snapshot {
        server_time: 1000,
        valid: true,
        player_state: ps,
        ..Snapshot::default()
    });
    rt.tick_frame(
        &clipmap,
        CGameFrameInput {
            cg_time_ms: 1000,
            ..CGameFrameInput::default()
        },
    )
    .expect("initial frame");
    rt.tick_frame(
        &clipmap,
        CGameFrameInput {
            cg_time_ms: 1200,
            ..CGameFrameInput::default()
        },
    )
    .expect("post-delay frame");
    rt
}

fn assert_single_local_no_ammo_cue(audio: &[CGameAudioEvent], client_num: i32) {
    assert_eq!(audio.len(), 1, "expected exactly one local cue: {audio:?}");
    match &audio[0] {
        CGameAudioEvent::ChannelSound {
            entity_num,
            channel,
            sound_path,
            origin,
            ..
        } => {
            assert_eq!(*entity_num, client_num);
            assert_eq!(*channel, CHAN_WEAPON);
            assert_eq!(*origin, None, "selection cue must be local/non-spatial");
            assert_eq!(sound_path.as_ref(), DEFAULT_NO_AMMO_SOUND);
        }
        other => panic!("expected local ChannelSound cue, got {other:?}"),
    }
}

#[test]
fn cg_weap_switch_no_ammo_sounds_controls_explicit_bank_and_alt_cues() {
    use WeaponId as W;
    // Empty MP40 and empty Thompson in bank 3 -> pressing bank 3 fails and emits ONE local cue.
    let mut ps = player(AXIS, &[W::Knife, W::Luger, W::Mp40, W::Thompson], W::Luger);
    ps.client_num = 3;
    empty(&mut ps, W::Mp40);
    empty(&mut ps, W::Thompson);
    let mut rt = runtime_with_ps(ps);
    rt.weapon_selection.config.weap_bank_collisions = true;

    let out = rt
        .weapon_command(&CmdArgs::tokenize("weaponbank 3"))
        .expect("owned command");
    assert_single_local_no_ammo_cue(&out.audio, 3);
    assert_eq!(rt.weapon_selection.selected(), W::Luger);

    // Bank 8 has no owned weapon (no binoculars) -> silent even with cvar on.
    let out = rt
        .weapon_command(&CmdArgs::tokenize("weaponbank 8"))
        .expect("owned command");
    assert!(
        out.audio.is_empty(),
        "unowned non-grenade bank stays silent"
    );

    // Disabling `cg_weapSwitchNoAmmoSounds` silences the explicit bank failure.
    let mut cvars = BTreeMap::new();
    cvars.insert("cg_weapSwitchNoAmmoSounds".to_owned(), "0".to_owned());
    rt.update_cvars(&|k| cvars.get(k).cloned());
    assert!(!rt.weapon_selection.config.weap_switch_no_ammo_sounds);
    let out = rt
        .weapon_command(&CmdArgs::tokenize("weaponbank 3"))
        .expect("owned command");
    assert!(
        out.audio.is_empty(),
        "cvar=0 must suppress switch no-ammo sound"
    );

    // If another weapon in bank 3 IS loaded, the switch succeeds silently without a failure cue.
    let mut ps_mixed = player(
        AXIS,
        &[W::Knife, W::Luger, W::Mp40, W::MobileMg42],
        W::Luger,
    );
    empty(&mut ps_mixed, W::Mp40);
    let mut rt_mixed = runtime_with_ps(ps_mixed);
    rt_mixed.weapon_selection.config.weap_bank_collisions = true;
    let out = rt_mixed
        .weapon_command(&CmdArgs::tokenize("weaponbank 3"))
        .expect("owned command");
    assert_eq!(rt_mixed.weapon_selection.selected(), W::MobileMg42);
    assert!(
        out.audio.is_empty(),
        "successful bank switch must stay silent"
    );

    // `weapalt` onto an empty rifle grenade also respects `cg_weapSwitchNoAmmoSounds`.
    let mut ps_eng = player(AXIS, &[W::Knife, W::Luger, W::Kar98, W::Gpg40], W::Kar98);
    ps_eng.client_num = 5;
    empty(&mut ps_eng, W::Gpg40);
    let mut rt_eng = runtime_with_ps(ps_eng);
    let out = rt_eng
        .weapon_command(&CmdArgs::tokenize("weapalt"))
        .expect("owned command");
    assert_single_local_no_ammo_cue(&out.audio, 5);
    assert_eq!(rt_eng.weapon_selection.selected(), W::Kar98);

    rt_eng.update_cvars(&|k| cvars.get(k).cloned());
    let out = rt_eng
        .weapon_command(&CmdArgs::tokenize("weapalt"))
        .expect("owned command");
    assert!(out.audio.is_empty());
}

#[test]
fn spent_team_grenade_plays_one_no_ammo_cue_without_ownership_bit() {
    use WeaponId as W;
    // Axis player whose last grenade was thrown: `WP_GRENADE_LAUNCHER` bit is no longer set.
    let mut axis_ps = player(AXIS, &[W::Knife, W::Luger, W::Mp40], W::Mp40);
    axis_ps.client_num = 2;
    let mut rt_axis = runtime_with_ps(axis_ps);
    let out = rt_axis
        .weapon_command(&CmdArgs::tokenize("weaponbank 4"))
        .expect("owned command");
    assert_single_local_no_ammo_cue(&out.audio, 2);
    assert_eq!(rt_axis.weapon_selection.selected(), W::Mp40);

    // Turning the cvar off silences the spent grenade cue.
    let mut cvars = BTreeMap::new();
    cvars.insert("cg_weapSwitchNoAmmoSounds".to_owned(), "0".to_owned());
    rt_axis.update_cvars(&|k| cvars.get(k).cloned());
    let out = rt_axis
        .weapon_command(&CmdArgs::tokenize("weaponbank 4"))
        .expect("owned command");
    assert!(out.audio.is_empty());

    // Allied player whose `WP_GRENADE_PINEAPPLE` bit was cleared after the last throw.
    let mut allies_ps = player(ALLIES, &[W::Knife, W::Colt, W::Thompson], W::Thompson);
    allies_ps.client_num = 4;
    let mut rt_allies = runtime_with_ps(allies_ps);
    let out = rt_allies
        .weapon_command(&CmdArgs::tokenize("weaponbank 4"))
        .expect("owned command");
    assert_single_local_no_ammo_cue(&out.audio, 4);
    assert_eq!(rt_allies.weapon_selection.selected(), W::Thompson);
}

#[test]
fn automatic_probes_stay_silent_and_actual_dry_fire_remains_audible() {
    use WeaponId as W;
    // Automatic / scroll probes (`weapnext`, `weapprev`, `weaplastused`) never emit switch cues.
    let mut ps = player(AXIS, &[W::Knife, W::Luger, W::Mp40], W::Luger);
    ps.client_num = 1;
    empty(&mut ps, W::Mp40);
    let mut rt = runtime_with_ps(ps);

    for cmd in [
        "weapnext",
        "weapprev",
        "weapnextinbank",
        "weapprevinbank",
        "weaplastused",
    ] {
        let out = rt
            .weapon_command(&CmdArgs::tokenize(cmd))
            .expect("owned command");
        assert!(
            out.audio.is_empty(),
            "{cmd} probe must stay silent: {:?}",
            out.audio
        );
    }

    // Disabling `cg_weapSwitchNoAmmoSounds` silences bank switches but preserves `EV_NOAMMO`
    // dry-fire clicks when firing an empty weapon.
    let mut cvars = BTreeMap::new();
    cvars.insert("cg_weapSwitchNoAmmoSounds".to_owned(), "0".to_owned());
    rt.update_cvars(&|k| cvars.get(k).cloned());

    let clipmap = ClipMap::empty();
    let mut dry_ps = player(AXIS, &[W::Knife, W::Luger, W::Mp40], W::Mp40);
    dry_ps.client_num = 1;
    empty(&mut dry_ps, W::Mp40);
    dry_ps.event_sequence = 1;
    dry_ps.events[0] = EntityEvent::NoAmmo.as_raw();
    rt.interpolator.push_snapshot(Snapshot {
        server_time: 1400,
        valid: true,
        player_state: dry_ps,
        ..Snapshot::default()
    });
    let frame_out = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1400,
                ..CGameFrameInput::default()
            },
        )
        .expect("dry-fire frame");
    assert!(
        frame_out.audio.iter().any(|ev| matches!(
            ev,
            CGameAudioEvent::ChannelSound {
                channel: CHAN_AUTO,
                sound_path,
                ..
            } if sound_path.as_ref() == DEFAULT_NO_AMMO_SOUND
        )),
        "actual EV_NOAMMO dry-fire sound must remain audible when cg_weapSwitchNoAmmoSounds=0, \
         got {:?}",
        frame_out.audio
    );
}

#[test]
fn weapalt_checks_mortar_water_depth_and_mg_pronedelay_air_lock() {
    use WeaponId as W;

    struct WaterPlaneWorld {
        surface_z: f32,
    }

    impl PmoveWorld for WaterPlaneWorld {
        fn trace(
            &self,
            _start: Vec3,
            end: Vec3,
            _mins: Vec3,
            _maxs: Vec3,
            _mask: u32,
        ) -> TraceResult {
            TraceResult {
                end_pos: end,
                ..TraceResult::default()
            }
        }

        fn point_contents(&self, point: Vec3) -> u32 {
            if point.z <= self.surface_z {
                CONTENTS_WATER
            } else {
                0
            }
        }
    }

    // 1. Mortar deployment rejected when `water_level == 3` or crouch eye is inside `MASK_WATER`.
    let mut mortar_ps = player(AXIS, &[W::Mortar, W::MortarSet], W::Mortar);
    mortar_ps.ground_entity_num = 0;
    mortar_ps.origin = Vec3::new(0.0, 0.0, 10.0);
    mortar_ps.crouch_view_height = 16.0;

    let deep_water = WaterPlaneWorld { surface_z: 30.0 };
    assert!(mortar_crouch_eye_in_water(&mortar_ps, &deep_water));
    let shallow_water = WaterPlaneWorld { surface_z: 20.0 };
    assert!(!mortar_crouch_eye_in_water(&mortar_ps, &shallow_water));

    let mut sel = selection(W::Mortar);
    let mut console = Vec::new();
    let submerged_ctx = WeaponSelectContext {
        water_level: 3,
        ..ctx(&mortar_ps, 1_000)
    };
    sel.alt_weapon(&submerged_ctx, &mut console);
    assert_eq!(sel.selected(), W::Mortar, "water_level == 3 blocks mortar");

    let crouch_water_ctx = WeaponSelectContext {
        crouch_eye_in_water: true,
        ..ctx(&mortar_ps, 1_000)
    };
    sel.alt_weapon(&crouch_water_ctx, &mut console);
    assert_eq!(
        sel.selected(),
        W::Mortar,
        "crouch eye in MASK_WATER blocks mortar"
    );

    // Dry ground allows mortar deployment.
    let dry_ctx = ctx(&mortar_ps, 1_000);
    sel.alt_weapon(&dry_ctx, &mut console);
    assert_eq!(sel.selected(), W::MortarSet);

    // 2. Mobile MG auto-prone refused while airborne when `pronedelay & PRONEDELAY_JUMP != 0`.
    let mut mg_ps = player(AXIS, &[W::MobileMg42, W::MobileMg42Set], W::MobileMg42);
    mg_ps.ground_entity_num = ENTITYNUM_NONE;
    mg_ps.stats[STAT_AIRLEFT] = HOLDBREATHTIME as i16;

    let mut mg_sel = selection(W::MobileMg42);
    let mut mg_console = Vec::new();
    let air_locked_ctx = WeaponSelectContext {
        pronedelay: PRONEDELAY_JUMP,
        ..ctx(&mg_ps, 1_000)
    };
    mg_sel.alt_weapon(&air_locked_ctx, &mut mg_console);
    assert_eq!(
        mg_sel.selected(),
        W::MobileMg42,
        "pronedelay & PRONEDELAY_JUMP blocks airborne MG auto-prone"
    );
    assert!(mg_console.is_empty());

    // Without `PRONEDELAY_JUMP` (or while grounded), MG auto-prone succeeds and emits `+prone`.
    let air_unlocked_ctx = WeaponSelectContext {
        pronedelay: 0,
        ..ctx(&mg_ps, 1_000)
    };
    mg_sel.alt_weapon(&air_unlocked_ctx, &mut mg_console);
    assert_eq!(mg_sel.selected(), W::MobileMg42Set);
    assert_eq!(mg_console, vec!["+prone".to_owned(), "-prone".to_owned()]);

    mg_ps.ground_entity_num = 0;
    let mut grounded_sel = selection(W::MobileMg42);
    let mut grounded_console = Vec::new();
    let grounded_ctx = WeaponSelectContext {
        pronedelay: PRONEDELAY_JUMP,
        ..ctx(&mg_ps, 1_000)
    };
    grounded_sel.alt_weapon(&grounded_ctx, &mut grounded_console);
    assert_eq!(grounded_sel.selected(), W::MobileMg42Set);
    assert_eq!(
        grounded_console,
        vec!["+prone".to_owned(), "-prone".to_owned()]
    );
}

#[test]
fn covert_ops_spawn_selects_silenced_pistol_without_toggling_silencer() {
    use WeaponId as W;
    use etgold_cgame::bg_public::{PERS_SPAWN_COUNT, WEAPON_DROPPING};
    use etgold_net::UserCmd;
    use etgold_physics::STAT_PLAYER_CLASS;
    use etgold_physics::bg_classes::PC_COVERTOPS;

    // Axis Covert Ops spawns holding K43 with Silenced Luger (+ unsilenced Luger alt).
    let mut ps = player(
        AXIS,
        &[W::Knife, W::Luger, W::SilencedLuger, W::K43],
        W::K43,
    );
    ps.stats[STAT_PLAYER_CLASS] = PC_COVERTOPS as i16;
    ps.persistant[PERS_SPAWN_COUNT] = 1;
    ps.command_time = 1000;
    let mut rt = runtime_with_ps(ps.clone());

    assert_eq!(rt.prediction.silenced_side_arm(), 1);
    rt.weapon_command(&CmdArgs::tokenize("weaponbank 2"));
    assert_eq!(
        rt.weapon_selection.selected(),
        W::SilencedLuger,
        "selecting bank 2 on Covert Ops spawn must request the silenced pistol directly"
    );

    // Unsilencing the pistol during the life clears bit 0 of `silenced_side_arm`.
    let clipmap = ClipMap::empty();
    let mut unsilence_ps = ps.clone();
    unsilence_ps.weapon = W::SilencedLuger.as_i32();
    unsilence_ps.next_weapon = W::Luger.as_i32();
    unsilence_ps.weaponstate = WEAPON_DROPPING;
    unsilence_ps.weapon_time = 10;
    unsilence_ps.command_time = 1200;
    rt.interpolator.push_snapshot(Snapshot {
        server_time: 1200,
        valid: true,
        player_state: unsilence_ps,
        ..Snapshot::default()
    });
    rt.prediction.record_usercmd(UserCmd {
        server_time: 1250,
        weapon: W::Luger.as_i32() as u8,
        ..UserCmd::default()
    });
    rt.tick_frame(
        &clipmap,
        CGameFrameInput {
            cg_time_ms: 1250,
            ..CGameFrameInput::default()
        },
    )
    .expect("unsilence frame");
    assert_eq!(rt.prediction.silenced_side_arm(), 0);

    // Respawning after an unsilenced life resets `silenced_side_arm` back to 1.
    let mut respawn_ps = ps;
    respawn_ps.persistant[PERS_SPAWN_COUNT] = 2;
    respawn_ps.command_time = 1400;
    rt.interpolator.push_snapshot(Snapshot {
        server_time: 1400,
        valid: true,
        player_state: respawn_ps,
        ..Snapshot::default()
    });
    rt.tick_frame(
        &clipmap,
        CGameFrameInput {
            cg_time_ms: 1400,
            ..CGameFrameInput::default()
        },
    )
    .expect("respawn frame");
    rt.tick_frame(
        &clipmap,
        CGameFrameInput {
            cg_time_ms: 1600,
            ..CGameFrameInput::default()
        },
    )
    .expect("post-respawn frame");
    assert_eq!(rt.prediction.silenced_side_arm(), 1);
    rt.weapon_command(&CmdArgs::tokenize("weaponbank 2"));
    assert_eq!(rt.weapon_selection.selected(), W::SilencedLuger);

    // Allied Covert Ops spawns holding Garand with Silenced Colt (+ unsilenced Colt alt).
    let mut ps = player(
        ALLIES,
        &[W::Knife, W::Colt, W::SilencedColt, W::Garand],
        W::Garand,
    );
    ps.stats[STAT_PLAYER_CLASS] = PC_COVERTOPS as i16;
    ps.persistant[PERS_SPAWN_COUNT] = 1;
    let mut allied_rt = runtime_with_ps(ps);
    assert_eq!(allied_rt.prediction.silenced_side_arm(), 1);
    allied_rt.weapon_command(&CmdArgs::tokenize("weaponbank 2"));
    assert_eq!(allied_rt.weapon_selection.selected(), W::SilencedColt);
}

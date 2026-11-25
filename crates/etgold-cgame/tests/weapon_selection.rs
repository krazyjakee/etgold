//! Client weapon selection (Issue #73): weapon banks with and without
//! `cg_weapBankCollisions`, `weapnext` / `weapprev` cycling that skips empty weapons, `weapalt`,
//! `weaplastused`, no-ammo auto-switch and `cg_uinfo`.

use std::collections::BTreeMap;

use etgold_cgame::events::EntityEvent;
use etgold_cgame::weapons::{WeaponId, WeaponSelectContext, WeaponSelection};
use etgold_cgame::{CGameFrameInput, CGameRuntime};
use etgold_cvar::CmdArgs;
use etgold_net::{PlayerState, Snapshot};
use etgold_physics::{ClipMap, PERS_TEAM, STAT_HEALTH, weapon_entry};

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

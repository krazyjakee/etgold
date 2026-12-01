//! Weapon fire / reload / switch / grenade / sprint differential checks.

use super::*;

#[test]
fn differential_weapon_fire_reload_and_switch_match() {
    let cm = flat_floor();
    // MP40: fire through a clip (auto reload), then switch to the Luger and fire it.
    let cmds: Vec<UserCmd> = (1..=1000)
        .map(|tick| {
            let (buttons, weapon) = match tick {
                1..=600 => (Buttons::ATTACK, 3),
                601..=900 => (Buttons::empty(), 3),
                901..=950 => (Buttons::empty(), 2),
                _ => (Buttons::ATTACK, 2),
            };
            cmd_at(
                tick,
                PmoveInput {
                    buttons,
                    forward_move: if tick % 200 < 100 { 127 } else { 0 },
                    ..PmoveInput::default()
                },
                weapon,
            )
        })
        .collect();

    let run = run_differential(
        "weapon",
        &cm,
        armed_player(3, 30, 60),
        &cmds,
        10,
        DiffOptions {
            optimize: false,
            spread_tolerance: 2,
        },
    );
    let last = run.server.last().expect("ran");
    assert_eq!(last.weapon, 2, "switched to the luger");
    assert_eq!(last.ammoclip[3], 30, "mp40 reloaded");
    assert_eq!(last.ammo[3], 30);
    assert!(last.ammoclip[2] < 8, "luger fired");
    assert!(
        run.server
            .iter()
            .any(|ps| ps.weaponstate == WeaponState::Reloading as i32),
        "reload predicted"
    );
}

/// A player carrying `weapons`, holding `weapon`, with `(ammo index, clip, reserve)` ammo.
fn armed_with(weapons: &[i32], weapon: i32, ammo: &[(usize, i16, i16)]) -> PlayerState {
    let mut ps = make_initial_player_state(Vec3::new(0.0, 0.0, 24.125));
    ps.weapon = weapon;
    for &w in weapons {
        ps.weapons[(w / 32) as usize] |= 1 << (w % 32);
    }
    for &(index, clip, reserve) in ammo {
        ps.ammoclip[index] = clip;
        ps.ammo[index] = reserve;
    }
    ps
}

/// `ticks` commands holding `buttons` for the first `hold` ticks of every `period` with
/// `weapon` selected.
fn attack_cycles(ticks: i32, period: i32, hold: i32, weapon: u8) -> Vec<UserCmd> {
    (1..=ticks)
        .map(|tick| {
            let buttons = if tick % period < hold {
                Buttons::ATTACK
            } else {
                Buttons::empty()
            };
            cmd_at(
                tick,
                PmoveInput {
                    buttons,
                    ..PmoveInput::default()
                },
                weapon,
            )
        })
        .collect()
}

/// Weapon differentials: `aimSpreadScaleFloat` is not networked, so a full replay resumes
/// from the integer `aimSpreadScale` exactly like the reference client; that fraction is the
/// only tolerated difference.
const WEAPON_DIFF: DiffOptions = DiffOptions {
    optimize: false,
    spread_tolerance: 2,
};

#[test]
fn differential_multiple_grenade_throws_match() {
    const WP_GRENADE_LAUNCHER: i32 = 4;
    let cm = flat_floor();
    let initial = armed_with(&[WP_GRENADE_LAUNCHER], WP_GRENADE_LAUNCHER, &[(4, 4, 0)]);
    // Cook for 320 ms and release, three times.
    let cmds = attack_cycles(1200, 400, 40, WP_GRENADE_LAUNCHER as u8);
    let run = run_differential("grenades", &cm, initial, &cmds, 10, WEAPON_DIFF);
    let last = run.server.last().expect("ran");
    assert!(
        last.ammoclip[4] <= 2,
        "several grenades thrown: {}",
        last.ammoclip[4]
    );
}

#[test]
fn differential_multiple_rifle_grenades_match() {
    const WP_CARBINE: i32 = 24;
    const WP_M7: i32 = 38;
    let cm = flat_floor();
    let initial = armed_with(&[WP_CARBINE, WP_M7], WP_M7, &[(24, 8, 24), (38, 4, 0)]);
    let cmds = attack_cycles(1200, 300, 30, WP_M7 as u8);
    let run = run_differential("rifle_grenades", &cm, initial, &cmds, 10, WEAPON_DIFF);
    let last = run.server.last().expect("ran");
    assert!(
        last.ammoclip[38] < 4,
        "rifle grenades fired: {}",
        last.ammoclip[38]
    );
}

#[test]
fn differential_empty_clip_scoped_rifle_unscope_timing_matches() {
    const WP_K43: i32 = 31;
    const WP_K43_SCOPE: i32 = 41;
    let cm = flat_floor();
    // Two rounds, no reserve: the scoped rifle runs dry while scoped.
    let initial = armed_with(&[WP_K43, WP_K43_SCOPE], WP_K43_SCOPE, &[(31, 2, 0)]);
    let cmds = attack_cycles(600, 600, 400, WP_K43_SCOPE as u8);
    let run = run_differential("scoped_empty", &cm, initial, &cmds, 10, WEAPON_DIFF);
    assert_eq!(
        run.server.last().expect("ran").ammoclip[31],
        0,
        "clip emptied"
    );
}

#[test]
fn differential_medic_adrenaline_sprint_matches() {
    let cm = flat_floor();
    let sprint: Vec<UserCmd> = (1..=300)
        .map(|tick| {
            cmd_at(
                tick,
                PmoveInput {
                    buttons: Buttons::SPRINT,
                    forward_move: 127,
                    ..PmoveInput::default()
                },
                0,
            )
        })
        .collect();
    let mut adrenaline = make_initial_player_state(Vec3::new(0.0, 0.0, 24.125));
    adrenaline.powerups[PW_ADRENALINE] = T0 + 10_000;
    let run = run_differential(
        "adrenaline",
        &cm,
        adrenaline,
        &sprint,
        10,
        DiffOptions::default(),
    );
    let last = run.server.last().expect("ran");
    assert_eq!(
        i32::from(last.stats[STAT_SPRINTTIME]),
        MAX_SPRINT_TIME,
        "adrenaline sprint never tires"
    );
    // Control: the same sprint without adrenaline drains stamina.
    let tired = run_differential(
        "no_adrenaline",
        &cm,
        make_initial_player_state(Vec3::new(0.0, 0.0, 24.125)),
        &sprint,
        10,
        DiffOptions::default(),
    );
    let last = tired.server.last().expect("ran");
    assert!(i32::from(last.stats[STAT_SPRINTTIME]) < MAX_SPRINT_TIME);
}

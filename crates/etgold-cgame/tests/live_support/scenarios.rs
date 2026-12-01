//! Scripted `UserCmd` input scenarios and loadouts.

use super::*;

/// Scripted per-frame input (angles are relative to the spawn `delta_angles`).
#[derive(Debug, Clone, Copy, Default)]
pub struct Input {
    pub forward: i8,
    pub right: i8,
    pub up: i8,
    pub buttons: u8,
    pub wbuttons: u8,
    pub pitch: f32,
    pub yaw: f32,
    /// Weapon override (`None` = keep the current weapon).
    pub weapon: Option<u8>,
}

/// Weapons of the joined class.
#[derive(Debug, Clone, Copy)]
pub struct Loadout {
    /// `team` argument (`r` / `b`).
    pub team: &'static str,
    /// `PC_*` class number.
    pub class: u8,
    /// Requested primary `weapon_t`.
    pub primary: u8,
    /// Requested secondary `weapon_t`.
    pub secondary: u8,
}

/// Allied Covert Ops with a Sten (overheats after 1.2 s) and a Colt.
pub const COVERT_STEN: Loadout = Loadout {
    team: "b",
    class: 4,
    primary: 10,
    secondary: 7,
};

/// Positioning step run before a scenario script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setup {
    None,
    /// Turn to face the nearest wall (prone legs-against-wall).
    FaceNearestWall,
    /// `setviewpos` into a water volume found in the BSP (needs devmap).
    Water,
    /// `setviewpos` in front of a `SURF_LADDER` face found in the BSP (needs devmap).
    Ladder,
    /// `setviewpos` onto the top of a brush mover (goldrush tank, a lift or a door) found in
    /// the BSP entities and the snapshot (needs devmap).
    Mover,
}

/// A scripted `UserCmd` trajectory.
#[derive(Clone, Copy)]
pub struct Scenario {
    pub name: &'static str,
    pub setup: Setup,
    pub duration_ms: i32,
    pub script: fn(i32, &Loadout) -> Input,
}

fn pulse(t: i32, period: i32, width: i32) -> bool {
    t.rem_euclid(period) < width
}

/// Trajectories that need no positioning (used by every matrix cell).
pub fn quick_scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            name: "idle",
            setup: Setup::None,
            duration_ms: 800,
            script: |_, _| Input::default(),
        },
        Scenario {
            name: "run_sprint_turn",
            setup: Setup::None,
            duration_ms: 1800,
            script: |t, _| Input {
                forward: 127,
                buttons: buttons::BUTTON_SPRINT,
                yaw: t as f32 * 0.06,
                ..Input::default()
            },
        },
        Scenario {
            name: "strafe_jump",
            setup: Setup::None,
            duration_ms: 3000,
            script: |t, _| {
                let side: i8 = if (t / 700) % 2 == 0 { 127 } else { -127 };
                Input {
                    forward: 127,
                    right: side,
                    up: if pulse(t, 700, 120) { 127 } else { 0 },
                    yaw: (t as f32 * 0.004).sin() * 40.0,
                    ..Input::default()
                }
            },
        },
        Scenario {
            name: "crouch_walk_back",
            setup: Setup::None,
            duration_ms: 1500,
            script: |t, _| Input {
                forward: if t < 750 { 127 } else { -127 },
                right: 64,
                up: -127,
                ..Input::default()
            },
        },
        Scenario {
            name: "weapon_fire_reload_switch",
            setup: Setup::None,
            duration_ms: 6000,
            script: |t, l| match t {
                0..1000 => Input {
                    buttons: buttons::BUTTON_ATTACK,
                    pitch: 10.0,
                    ..Input::default()
                },
                1000..1150 => Input {
                    wbuttons: buttons::WBUTTON_RELOAD,
                    ..Input::default()
                },
                1150..4300 => Input::default(),
                4300..5200 => Input {
                    weapon: Some(l.secondary),
                    buttons: if pulse(t, 300, 40) {
                        buttons::BUTTON_ATTACK
                    } else {
                        0
                    },
                    ..Input::default()
                },
                _ => Input {
                    weapon: Some(l.primary),
                    ..Input::default()
                },
            },
        },
    ]
}

/// Every trajectory, including BSP-discovered water / ladder / wall positions (needs devmap).
pub fn full_scenarios() -> Vec<Scenario> {
    let mut all = quick_scenarios();
    all.extend([
        Scenario {
            name: "jump_land_lean",
            setup: Setup::None,
            duration_ms: 2400,
            script: |t, _| Input {
                up: if pulse(t, 900, 100) { 127 } else { 0 },
                wbuttons: match t {
                    0..800 => buttons::WBUTTON_LEANLEFT,
                    800..1600 => buttons::WBUTTON_LEANRIGHT,
                    _ => 0,
                },
                ..Input::default()
            },
        },
        Scenario {
            name: "overheat",
            setup: Setup::None,
            duration_ms: 4500,
            script: |t, l| Input {
                weapon: Some(l.primary),
                buttons: if t < 2500 { buttons::BUTTON_ATTACK } else { 0 },
                pitch: 5.0,
                ..Input::default()
            },
        },
        Scenario {
            name: "prone_legs_against_wall",
            setup: Setup::FaceNearestWall,
            duration_ms: 5200,
            script: |t, _| Input {
                // `+prone` is a toggle on the press edge.
                wbuttons: if (100..200).contains(&t) || (4600..4700).contains(&t) {
                    buttons::WBUTTON_PRONE
                } else {
                    0
                },
                forward: if (1200..4400).contains(&t) { 127 } else { 0 },
                right: if (2800..3600).contains(&t) { 127 } else { 0 },
                ..Input::default()
            },
        },
        Scenario {
            name: "water_swim",
            setup: Setup::Water,
            duration_ms: 3000,
            script: |t, _| Input {
                forward: 127,
                up: if t < 1500 { -127 } else { 127 },
                yaw: t as f32 * 0.05,
                ..Input::default()
            },
        },
        Scenario {
            name: "ladder_climb",
            setup: Setup::Ladder,
            duration_ms: 3000,
            script: |t, _| Input {
                forward: if t < 2000 { 127 } else { -127 },
                pitch: if t < 2000 { -30.0 } else { 30.0 },
                ..Input::default()
            },
        },
    ]);
    all
}

/// Standing on a brush mover: `CG_AdjustPositionForMover` against `G_RunMover`. On goldrush
/// this is the tank, parked on its spline (`followspline` at spawn) until an Engineer repairs
/// it, so it does not move during the scenario.
pub fn mover_scenarios() -> Vec<Scenario> {
    vec![Scenario {
        name: "ride_mover",
        setup: Setup::Mover,
        duration_ms: 8000,
        script: |t, _| Input {
            // Stand, then shuffle a little (still on top) and stand again.
            forward: if (3000..3400).contains(&t) {
                40
            } else if (4400..4800).contains(&t) {
                -40
            } else {
                0
            },
            ..Input::default()
        },
    }]
}

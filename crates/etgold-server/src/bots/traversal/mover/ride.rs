//! Wait-board-ride-disembark state machine for Classic W:ET trams, trains, boats, and lifts.

use glam::Vec3;

/// Distance (Quake units) within which a lift/tram is considered arrived at a station.
pub const RIDE_STATION_ARRIVE_RADIUS: f32 = 64.0;

/// Maximum mover speed (Quake units/sec) at which a bot boards or disembarks cleanly.
pub const RIDE_MAX_BOARD_SPEED: f32 = 24.0;

/// Interval (ms) before re-pressing a lift/tram call button if the mover still has not arrived.
pub const RIDE_CALL_RETRY_MS: i32 = 4_500;

/// Safety timeout (ms) before aborting a stalled lift/tram ride wait so bots never deadlock.
pub const RIDE_WAIT_TIMEOUT_MS: i32 = 20_000;

/// Reach distance (Quake units) for pressing a lift/tram call or in-cab start button.
const RIDE_BUTTON_ACTIVATE_RADIUS: f32 = 76.0;

/// Phase of the wait-board-ride-disembark state machine for trams, trains, boats, and lifts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum RideMoverPhase {
    #[default]
    Idle,
    /// Mover is not at the boarding station: go press/shoot its paired `func_button`.
    CallingMover { called_at_ms: i32, press_count: u8 },
    /// Wait safely at the station edge until the mover arrives and slows below boarding speed.
    WaitingAtStation { wait_started_ms: i32 },
    /// Step onto the mover's ride deck.
    Boarding { started_ms: i32 },
    /// Stay centered on the moving deck (pressing in-cab start button if needed) until arrival.
    Riding {
        boarded_at_ms: i32,
        ride_button_pressed: bool,
    },
    /// Step cleanly off the mover onto the destination walkable polygon.
    Disembarking { started_ms: i32 },
    /// Successfully disembarked at destination.
    Completed,
    /// Aborted cleanly after mover became unavailable or wait timed out.
    Aborted,
}

/// Static route and station geometry for a rideable `script_mover` (tram, train, boat, or lift).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RideMoverSpec {
    /// World position of the mover when docked at the boarding station.
    pub board_station_pos: Vec3,
    /// Safe waiting position off the mover track/shaft near the boarding station.
    pub wait_pos: Vec3,
    /// World position of the mover when docked at the destination station.
    pub disembark_station_pos: Vec3,
    /// Walkable exit polygon point off the mover at the destination station.
    pub exit_walkable_pos: Vec3,
    /// Local offset on the mover's deck where the riding bot stands.
    pub ride_deck_offset: Vec3,
    /// Optional paired `func_button` to call the lift/tram to the boarding station.
    pub call_button_pos: Option<Vec3>,
    /// `true` when the call button is damage-triggered (shootable) rather than `+activate`.
    pub call_button_shootable: bool,
    /// Optional in-cab button pressed once boarded to launch the lift/tram.
    pub ride_button_pos: Option<Vec3>,
    /// Station arrival tolerance in Quake units.
    pub station_arrive_radius: f32,
    /// Maximum mover speed (Quake units/sec) allowed for boarding/disembarking.
    pub max_board_speed: f32,
    /// Maximum wait duration (ms) before aborting a stalled ride.
    pub wait_timeout_ms: i32,
}

impl RideMoverSpec {
    /// Construct a standard lift/tram ride spec with default arrival tolerances and timeout.
    #[must_use]
    pub const fn new(
        board_station_pos: Vec3,
        wait_pos: Vec3,
        disembark_station_pos: Vec3,
        exit_walkable_pos: Vec3,
    ) -> Self {
        Self {
            board_station_pos,
            wait_pos,
            disembark_station_pos,
            exit_walkable_pos,
            ride_deck_offset: Vec3::ZERO,
            call_button_pos: None,
            call_button_shootable: false,
            ride_button_pos: None,
            station_arrive_radius: RIDE_STATION_ARRIVE_RADIUS,
            max_board_speed: RIDE_MAX_BOARD_SPEED,
            wait_timeout_ms: RIDE_WAIT_TIMEOUT_MS,
        }
    }
}

/// Live world observation fed into [`RideMoverController::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RideMoverObservation {
    pub now_ms: i32,
    pub bot_origin: Vec3,
    pub mover_origin: Vec3,
    pub mover_velocity: Vec3,
    pub mover_yaw_deg: f32,
    /// `false` if the mover entity was destroyed or unlinked.
    pub mover_available: bool,
}

/// Per-tick steering and interaction directive emitted by [`RideMoverController::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RideMoverCommand {
    pub phase: RideMoverPhase,
    pub move_target: Option<Vec3>,
    pub aim_target: Option<Vec3>,
    pub press_activate: bool,
    pub fire_weapon: bool,
    /// `true` while legitimately waiting or riding so stuck-kill recovery pauses cleanly.
    pub pause_stuck_detection: bool,
    pub urgent_sprint: bool,
}

/// Wait-board-ride-disembark state machine for Classic W:ET trams, trains, boats, and lifts
/// (including calling a distant lift/tram via its paired `func_button` before boarding).
#[derive(Debug, Clone, Copy, Default)]
pub struct RideMoverController {
    spec: Option<RideMoverSpec>,
    phase: RideMoverPhase,
    activate_pulse: bool,
}

impl RideMoverController {
    /// Create an idle ride controller.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            spec: None,
            phase: RideMoverPhase::Idle,
            activate_pulse: false,
        }
    }

    /// Current ride state-machine phase.
    #[inline]
    #[must_use]
    pub const fn phase(&self) -> RideMoverPhase {
        self.phase
    }

    /// `true` while actively coordinating a mover ride (calling, waiting, boarding, riding, or
    /// disembarking).
    #[inline]
    #[must_use]
    pub const fn is_active(&self) -> bool {
        !matches!(
            self.phase,
            RideMoverPhase::Idle | RideMoverPhase::Completed | RideMoverPhase::Aborted
        )
    }

    /// Start a new ride along `spec`.
    pub fn begin(&mut self, spec: RideMoverSpec, now_ms: i32) {
        self.spec = Some(spec);
        self.activate_pulse = false;
        self.phase = RideMoverPhase::WaitingAtStation {
            wait_started_ms: now_ms,
        };
    }

    /// Cancel any active ride and return to [`RideMoverPhase::Idle`].
    pub fn reset(&mut self) {
        self.spec = None;
        self.phase = RideMoverPhase::Idle;
        self.activate_pulse = false;
    }

    /// Compute the world-space position of the ride deck anchor for `obs`.
    #[must_use]
    fn deck_world_pos(spec: &RideMoverSpec, obs: &RideMoverObservation) -> Vec3 {
        let (sin, cos) = obs.mover_yaw_deg.to_radians().sin_cos();
        let off = spec.ride_deck_offset;
        let rx = off.x * cos - off.y * sin;
        let ry = off.x * sin + off.y * cos;
        obs.mover_origin + Vec3::new(rx, ry, off.z)
    }

    /// Advance the ride state machine by one tick.
    pub fn step(&mut self, obs: &RideMoverObservation) -> RideMoverCommand {
        let Some(spec) = self.spec else {
            return RideMoverCommand {
                phase: self.phase,
                move_target: None,
                aim_target: None,
                press_activate: false,
                fire_weapon: false,
                pause_stuck_detection: false,
                urgent_sprint: false,
            };
        };

        if !obs.mover_available || !obs.mover_origin.is_finite() || !obs.bot_origin.is_finite() {
            self.phase = RideMoverPhase::Aborted;
            return RideMoverCommand {
                phase: self.phase,
                move_target: None,
                aim_target: None,
                press_activate: false,
                fire_weapon: false,
                pause_stuck_detection: false,
                urgent_sprint: false,
            };
        }

        let mover_speed = obs.mover_velocity.length();
        let arrive_r = spec.station_arrive_radius.max(24.0);
        let at_board_station = obs.mover_origin.distance(spec.board_station_pos) <= arrive_r
            && mover_speed <= spec.max_board_speed;
        let at_disembark_station = obs.mover_origin.distance(spec.disembark_station_pos)
            <= arrive_r
            && mover_speed <= spec.max_board_speed;
        let deck_pos = Self::deck_world_pos(&spec, obs);
        let on_deck = obs.bot_origin.truncate().distance(deck_pos.truncate()) <= 52.0
            && (obs.bot_origin.z - deck_pos.z).abs() <= 56.0;

        match self.phase {
            RideMoverPhase::Idle | RideMoverPhase::Completed | RideMoverPhase::Aborted => {
                RideMoverCommand {
                    phase: self.phase,
                    move_target: None,
                    aim_target: None,
                    press_activate: false,
                    fire_weapon: false,
                    pause_stuck_detection: false,
                    urgent_sprint: false,
                }
            }
            RideMoverPhase::WaitingAtStation { wait_started_ms } => {
                if at_board_station {
                    self.phase = RideMoverPhase::Boarding {
                        started_ms: obs.now_ms,
                    };
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: Some(deck_pos),
                        aim_target: None,
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: false,
                        urgent_sprint: true,
                    };
                }
                if obs.now_ms.saturating_sub(wait_started_ms) >= spec.wait_timeout_ms {
                    self.phase = RideMoverPhase::Aborted;
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: None,
                        aim_target: None,
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: false,
                        urgent_sprint: false,
                    };
                }
                if spec.call_button_pos.is_some() && mover_speed <= spec.max_board_speed {
                    self.activate_pulse = false;
                    self.phase = RideMoverPhase::CallingMover {
                        called_at_ms: i32::MIN / 2,
                        press_count: 0,
                    };
                    return self.step(obs);
                }
                RideMoverCommand {
                    phase: self.phase,
                    move_target: Some(spec.wait_pos),
                    aim_target: Some(obs.mover_origin),
                    press_activate: false,
                    fire_weapon: false,
                    pause_stuck_detection: true,
                    urgent_sprint: false,
                }
            }
            RideMoverPhase::CallingMover {
                called_at_ms,
                press_count,
            } => {
                if at_board_station {
                    self.phase = RideMoverPhase::Boarding {
                        started_ms: obs.now_ms,
                    };
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: Some(deck_pos),
                        aim_target: None,
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: false,
                        urgent_sprint: true,
                    };
                }
                if press_count > 0 && mover_speed > spec.max_board_speed {
                    self.phase = RideMoverPhase::WaitingAtStation {
                        wait_started_ms: obs.now_ms,
                    };
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: Some(spec.wait_pos),
                        aim_target: Some(obs.mover_origin),
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: true,
                        urgent_sprint: false,
                    };
                }
                let Some(btn_pos) = spec.call_button_pos else {
                    self.phase = RideMoverPhase::WaitingAtStation {
                        wait_started_ms: obs.now_ms,
                    };
                    return self.step(obs);
                };
                if press_count >= 3 && obs.now_ms.saturating_sub(called_at_ms) >= RIDE_CALL_RETRY_MS
                {
                    self.phase = RideMoverPhase::Aborted;
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: None,
                        aim_target: None,
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: false,
                        urgent_sprint: false,
                    };
                }
                let dist = obs.bot_origin.distance(btn_pos);
                let in_reach = if spec.call_button_shootable {
                    dist <= 220.0
                } else {
                    dist <= RIDE_BUTTON_ACTIVATE_RADIUS
                };
                let ready_to_press = press_count == 0
                    || obs.now_ms.saturating_sub(called_at_ms) >= RIDE_CALL_RETRY_MS;
                let mut press_activate = false;
                let mut fire_weapon = false;
                if in_reach && ready_to_press {
                    if spec.call_button_shootable {
                        fire_weapon = true;
                        self.phase = RideMoverPhase::CallingMover {
                            called_at_ms: obs.now_ms,
                            press_count: press_count.saturating_add(1),
                        };
                    } else {
                        self.activate_pulse = !self.activate_pulse;
                        press_activate = self.activate_pulse;
                        if press_activate {
                            self.phase = RideMoverPhase::CallingMover {
                                called_at_ms: obs.now_ms,
                                press_count: press_count.saturating_add(1),
                            };
                        }
                    }
                }
                RideMoverCommand {
                    phase: self.phase,
                    move_target: Some(if in_reach && press_count > 0 {
                        spec.wait_pos
                    } else {
                        btn_pos
                    }),
                    aim_target: Some(btn_pos),
                    press_activate,
                    fire_weapon,
                    pause_stuck_detection: in_reach,
                    urgent_sprint: false,
                }
            }
            RideMoverPhase::Boarding { started_ms } => {
                if on_deck {
                    self.activate_pulse = false;
                    self.phase = RideMoverPhase::Riding {
                        boarded_at_ms: obs.now_ms,
                        ride_button_pressed: false,
                    };
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: Some(deck_pos),
                        aim_target: None,
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: true,
                        urgent_sprint: false,
                    };
                }
                if !at_board_station
                    && obs.mover_origin.distance(spec.board_station_pos) > arrive_r * 1.6
                {
                    self.phase = RideMoverPhase::WaitingAtStation {
                        wait_started_ms: obs.now_ms,
                    };
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: Some(spec.wait_pos),
                        aim_target: Some(obs.mover_origin),
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: true,
                        urgent_sprint: false,
                    };
                }
                if obs.now_ms.saturating_sub(started_ms) >= 6_000 {
                    self.phase = RideMoverPhase::Aborted;
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: None,
                        aim_target: None,
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: false,
                        urgent_sprint: false,
                    };
                }
                RideMoverCommand {
                    phase: self.phase,
                    move_target: Some(deck_pos),
                    aim_target: None,
                    press_activate: false,
                    fire_weapon: false,
                    pause_stuck_detection: false,
                    urgent_sprint: true,
                }
            }
            RideMoverPhase::Riding {
                boarded_at_ms,
                ride_button_pressed,
            } => {
                if at_disembark_station {
                    self.phase = RideMoverPhase::Disembarking {
                        started_ms: obs.now_ms,
                    };
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: Some(spec.exit_walkable_pos),
                        aim_target: None,
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: false,
                        urgent_sprint: true,
                    };
                }
                if !ride_button_pressed
                    && mover_speed <= spec.max_board_speed
                    && let Some(cab_btn) = spec.ride_button_pos
                {
                    let in_reach = obs.bot_origin.distance(cab_btn) <= RIDE_BUTTON_ACTIVATE_RADIUS;
                    let mut press = false;
                    if in_reach {
                        self.activate_pulse = !self.activate_pulse;
                        press = self.activate_pulse;
                        if press {
                            self.phase = RideMoverPhase::Riding {
                                boarded_at_ms,
                                ride_button_pressed: true,
                            };
                        }
                    }
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: Some(cab_btn),
                        aim_target: Some(cab_btn),
                        press_activate: press,
                        fire_weapon: false,
                        pause_stuck_detection: true,
                        urgent_sprint: false,
                    };
                }
                if obs.now_ms.saturating_sub(boarded_at_ms) >= spec.wait_timeout_ms * 2 {
                    self.phase = RideMoverPhase::Aborted;
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: None,
                        aim_target: None,
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: false,
                        urgent_sprint: false,
                    };
                }
                RideMoverCommand {
                    phase: self.phase,
                    move_target: Some(deck_pos),
                    aim_target: Some(spec.exit_walkable_pos),
                    press_activate: false,
                    fire_weapon: false,
                    pause_stuck_detection: true,
                    urgent_sprint: false,
                }
            }
            RideMoverPhase::Disembarking { started_ms } => {
                if obs
                    .bot_origin
                    .truncate()
                    .distance(spec.exit_walkable_pos.truncate())
                    <= 44.0
                    && (obs.bot_origin.z - spec.exit_walkable_pos.z).abs() <= 64.0
                {
                    self.phase = RideMoverPhase::Completed;
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: None,
                        aim_target: None,
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: false,
                        urgent_sprint: false,
                    };
                }
                if obs.now_ms.saturating_sub(started_ms) >= 6_000 {
                    self.phase = RideMoverPhase::Aborted;
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: None,
                        aim_target: None,
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: false,
                        urgent_sprint: false,
                    };
                }
                RideMoverCommand {
                    phase: self.phase,
                    move_target: Some(spec.exit_walkable_pos),
                    aim_target: None,
                    press_activate: false,
                    fire_weapon: false,
                    pause_stuck_detection: false,
                    urgent_sprint: true,
                }
            }
        }
    }
}

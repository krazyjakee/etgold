//! [`InputState`]: view angles, held buttons and `CL_CreateCmd` usercmd assembly.

use bevy::prelude::*;
use etgold_net::{UserCmd, buttons};

use super::kbutton::{KButtonId, KButtons};
use super::movement::{self, DoubleTapState, MouseFilter};
use super::settings::InputSettings;

/// Live client input state: view angles, held `+action` buttons, and the latest [`UserCmd`].
#[derive(Resource, Debug, Clone)]
pub struct InputState {
    /// View angles in degrees `[pitch, yaw, roll]` (`cl.viewangles`). Pitch is never clamped
    /// here: `PM_UpdateViewAngles` limits `cmd.angles + ps.delta_angles` by adjusting
    /// `delta_angles`, so recoil / prone / mounted offsets keep the full vertical range.
    pub view_angles_deg: [f32; 3],
    /// `kbutton_t`-style `+action` buttons, driven by `+name` / `-name` commands.
    pub buttons: KButtons,
    /// Currently requested weapon ID for `UserCmd::weapon`.
    pub selected_weapon: u8,
    /// Whether gameplay mouse-look and movement binds are active (disabled in menus/console).
    pub capture_gameplay_input: bool,
    /// Whether chat talk balloon flag (`BUTTON_TALK`) should be set on `UserCmd`.
    pub talking: bool,
    /// A key catcher (chat, console, Esc / Limbo menus, modal panels) owns input in game
    /// (`cls.keyCatchers != 0`), which also sets `BUTTON_TALK`. Kept by `build_usercmd_system`.
    pub key_catcher_active: bool,
    /// Monotonic client-side command timestamp in milliseconds (`com_frameTime`).
    pub server_time_ms: i32,
    /// Integer msec of the current frame (`com_frameTime - lastTime`).
    pub frame_msec: i32,
    /// Mouse counts accumulated since the last usercmd (`cl.mouseDx/Dy`).
    pub pending_mouse: Vec2,
    /// `m_filter` history.
    pub mouse_filter: MouseFilter,
    /// Double-tap detector (`cl.doubleTap`).
    pub double_tap: DoubleTapState,
    /// Analog joystick axes in SDL units / signs (`cl.joystickAxis`): LX, LY, RX, RY, LT, RT.
    pub joystick_axes: [f32; movement::JOY_AXES],
    /// Most recently assembled `usercmd_t` frame.
    pub last_user_cmd: UserCmd,
    /// `cl.cgameSensitivity` from `trap_SetUserCmdValue` (zoom sensitivity; `1.0` unzoomed).
    pub cgame_sensitivity: f32,
    /// Integer real-time msec at the previous frame, for [`Self::frame_msec`].
    last_frame_ms: Option<u64>,
}

impl Default for InputState {
    fn default() -> Self {
        Self {
            view_angles_deg: [0.0, 0.0, 0.0],
            buttons: KButtons::default(),
            selected_weapon: 0,
            capture_gameplay_input: false,
            talking: false,
            key_catcher_active: false,
            server_time_ms: 0,
            frame_msec: 0,
            pending_mouse: Vec2::ZERO,
            mouse_filter: MouseFilter::default(),
            double_tap: DoubleTapState::default(),
            joystick_axes: [0.0; movement::JOY_AXES],
            last_user_cmd: UserCmd::default(),
            cgame_sensitivity: 1.0,
            last_frame_ms: None,
        }
    }
}

impl InputState {
    fn mouse_params(
        settings: &InputSettings,
        strafe: bool,
        mlook: bool,
    ) -> movement::MouseMoveParams {
        // `m_pitch`'s sign is the single source of truth for vertical inversion (`m_pitch < 0`
        // is already inverted, so never negate a negative `m_pitch` a second time). If a caller
        // sets `invert_y = true` on a positive `m_pitch` struct literal, honour that once.
        let m_pitch = if settings.m_pitch < 0.0 {
            settings.m_pitch
        } else if settings.invert_y {
            -settings.m_pitch
        } else {
            settings.m_pitch
        };
        movement::MouseMoveParams {
            sensitivity: settings.sensitivity,
            accel: settings.cl_mouse_accel,
            m_pitch,
            m_yaw: settings.m_yaw,
            m_side: settings.m_side,
            m_forward: settings.m_forward,
            mlook,
            strafe,
        }
    }

    /// `CL_MouseMove`: `mx *= cl.cgameSensitivity` after acceleration, i.e. both the base
    /// sensitivity and the acceleration term scale by the cgame zoom sensitivity.
    fn scale_mouse_params(
        mut params: movement::MouseMoveParams,
        cgame_sensitivity: f32,
    ) -> movement::MouseMoveParams {
        let scale = if cgame_sensitivity.is_finite() {
            cgame_sensitivity.max(0.0)
        } else {
            1.0
        };
        params.sensitivity *= scale;
        params.accel *= scale;
        params
    }

    /// Keeps yaw in `[-180, 180]`. Pitch is deliberately not clamped (`CL_CreateCmd` only
    /// limits the per-frame pitch change): `angle2short` wraps it and `PM_UpdateViewAngles`
    /// clamps `cmd.angles[PITCH] + ps.delta_angles[PITCH]` to `±16000` itself.
    fn wrap_yaw(&mut self) {
        self.view_angles_deg[1] = wrap_angle_deg(self.view_angles_deg[1]);
    }

    /// Advances [`Self::server_time_ms`] / [`Self::frame_msec`] from an integer msec clock
    /// (`com_frameTime`), so a `com_maxfps 125` frame is exactly 8 msec.
    pub fn advance_frame_time(&mut self, now_ms: u64) {
        let msec = self
            .last_frame_ms
            .map_or(0, |last| now_ms.saturating_sub(last));
        self.last_frame_ms = Some(now_ms);
        self.frame_msec = i32::try_from(msec).unwrap_or(i32::MAX);
        self.server_time_ms = self.server_time_ms.wrapping_add(self.frame_msec);
    }

    /// Clears all held gameplay actions (e.g. when opening the console or limbo menu).
    pub fn clear_held_actions(&mut self) {
        self.buttons.clear();
    }

    /// `CL_CenterView_f`: levels the view, `cl.viewangles[PITCH] =
    /// -SHORT2ANGLE(cl.snap.ps.delta_angles[PITCH])`. `delta_pitch_deg` is the player state's
    /// `delta_angles[PITCH]` in degrees.
    pub fn center_view(&mut self, delta_pitch_deg: f32) {
        self.view_angles_deg[0] = -delta_pitch_deg;
    }

    /// `CL_CreateCmd`: keyboard turning, key moves, mouse, joystick and double tap, then
    /// the view angles. Consumes [`Self::pending_mouse`].
    pub fn create_cmd(&mut self, settings: &InputSettings, frame_msec: i32) -> UserCmd {
        // `CL_CreateNewCommands` caps the frame at 200 msec.
        let frame_msec = frame_msec.clamp(1, 200);
        let speed = self.buttons.is_active_id(KButtonId::Speed);
        let strafe = self.buttons.is_active_id(KButtonId::Strafe);
        let mlook = self.buttons.is_active_id(KButtonId::Mlook) || settings.cl_freelook;
        let old_pitch = self.view_angles_deg[0];

        movement::adjust_angles(
            &mut self.view_angles_deg,
            movement::TurnKeys {
                speed,
                strafe,
                left: self.buttons.key_state_id(KButtonId::Left),
                right: self.buttons.key_state_id(KButtonId::Right),
                lookup: self.buttons.key_state_id(KButtonId::Lookup),
                lookdown: self.buttons.key_state_id(KButtonId::Lookdown),
            },
            frame_msec,
            settings.cl_yawspeed,
            settings.cl_pitchspeed,
            settings.cl_anglespeedkey,
        );

        let mut cmd = self.build_user_cmd(self.server_time_ms, settings);

        let mut down = [false; movement::DT_NUM];
        for (slot, id) in down.iter_mut().zip(movement::DOUBLE_TAP_BUTTONS) {
            *slot = id.is_some_and(|id| self.buttons.is_down_this_frame_id(id));
        }
        cmd.double_tap = self.double_tap.update(
            self.server_time_ms,
            frame_msec,
            settings.cl_doubletapdelay,
            down,
        );

        let mouse = self
            .mouse_filter
            .filter(std::mem::take(&mut self.pending_mouse), settings.m_filter);
        movement::mouse_move(
            &mut self.view_angles_deg,
            &mut cmd,
            mouse,
            frame_msec,
            &Self::scale_mouse_params(
                Self::mouse_params(settings, strafe, mlook),
                self.cgame_sensitivity,
            ),
        );

        if settings.joy.enabled && settings.joy.use_analog {
            let axes = self.joystick_axes;
            movement::joystick_move(
                &mut self.view_angles_deg,
                &mut cmd,
                &axes,
                frame_msec,
                speed,
                strafe,
                self.buttons.is_active_id(KButtonId::Mlook),
                settings.cl_anglespeedkey,
                self.cgame_sensitivity,
                &settings.joy,
            );
        }

        // Never turn more than 90 degrees of pitch in one frame.
        self.view_angles_deg[0] = self.view_angles_deg[0].clamp(old_pitch - 90.0, old_pitch + 90.0);
        self.wrap_yaw();
        cmd.set_view_angles(
            self.view_angles_deg[0],
            self.view_angles_deg[1],
            self.view_angles_deg[2],
        );
        cmd
    }

    /// `CL_CmdButtons` + `CL_KeyMove` + `CL_FinishMove` (without mouse / joystick).
    #[must_use]
    pub fn build_user_cmd(&self, server_time_ms: i32, settings: &InputSettings) -> UserCmd {
        let mut cmd = UserCmd {
            server_time: server_time_ms,
            weapon: self.selected_weapon,
            ..UserCmd::default()
        };

        // Quantize [pitch, yaw, roll] via canonical id Tech 3 `angle2short`.
        cmd.set_view_angles(
            self.view_angles_deg[0],
            self.view_angles_deg[1],
            self.view_angles_deg[2],
        );

        let held = |id: KButtonId| self.buttons.is_down_this_frame_id(id);

        // CL_CmdButtons.
        if held(KButtonId::Attack) {
            cmd.buttons |= buttons::BUTTON_ATTACK;
        }
        // `CL_CmdButtons`: other players see the talk / menu icon and pmove blocks firing.
        if self.talking || self.key_catcher_active {
            cmd.buttons |= buttons::BUTTON_TALK;
        }
        if held(KButtonId::Salute) {
            cmd.buttons |= buttons::BUTTON_GESTURE;
        }
        if held(KButtonId::Sprint) {
            cmd.buttons |= buttons::BUTTON_SPRINT;
        }
        if held(KButtonId::Activate) {
            cmd.buttons |= buttons::BUTTON_ACTIVATE;
        }
        if self.buttons.any_down_this_frame() {
            cmd.buttons |= buttons::BUTTON_ANY;
        }
        if held(KButtonId::Attack2) {
            cmd.wbuttons |= buttons::WBUTTON_ATTACK2;
        }
        if held(KButtonId::Zoom) {
            cmd.wbuttons |= buttons::WBUTTON_ZOOM;
        }
        if held(KButtonId::Reload) {
            cmd.wbuttons |= buttons::WBUTTON_RELOAD;
        }
        if held(KButtonId::LeanLeft) {
            cmd.wbuttons |= buttons::WBUTTON_LEANLEFT;
        }
        if held(KButtonId::LeanRight) {
            cmd.wbuttons |= buttons::WBUTTON_LEANRIGHT;
        }
        if held(KButtonId::Prone) {
            cmd.wbuttons |= buttons::WBUTTON_PRONE;
        }

        // CL_KeyMove: `+speed` toggles between running and walking relative to `cl_run`.
        let running = self.buttons.is_active_id(KButtonId::Speed) ^ settings.cl_run;
        let movespeed = if running { 127.0 } else { 64.0 };
        if !running {
            cmd.buttons |= buttons::BUTTON_WALKING;
        }
        let ks = |id: KButtonId| self.buttons.key_state_id(id);
        // C accumulates into an `int`, truncating after each term.
        let step =
            |acc: i32, sign: f32, id: KButtonId| (acc as f32 + sign * movespeed * ks(id)) as i32;

        let mut side = 0;
        if self.buttons.is_active_id(KButtonId::Strafe) {
            side = step(side, 1.0, KButtonId::Right);
            side = step(side, -1.0, KButtonId::Left);
        }
        side = step(side, 1.0, KButtonId::MoveRight);
        side = step(side, -1.0, KButtonId::MoveLeft);
        // `+activate` turns strafing into leaning.
        if cmd.buttons & buttons::BUTTON_ACTIVATE != 0 {
            if side > 0 {
                cmd.wbuttons |= buttons::WBUTTON_LEANRIGHT;
            } else if side < 0 {
                cmd.wbuttons |= buttons::WBUTTON_LEANLEFT;
            }
            side = 0;
        }

        let mut up = step(0, 1.0, KButtonId::MoveUp);
        up = step(up, -1.0, KButtonId::MoveDown);
        let mut forward = step(0, 1.0, KButtonId::Forward);
        forward = step(forward, -1.0, KButtonId::Back);

        cmd.forward_move = movement::clamp_char(forward);
        cmd.right_move = movement::clamp_char(side);
        cmd.up_move = movement::clamp_char(up);
        cmd
    }
}

fn wrap_angle_deg(angle: f32) -> f32 {
    let mut wrapped = angle % 360.0;
    if wrapped > 180.0 {
        wrapped -= 360.0;
    } else if wrapped < -180.0 {
        wrapped += 360.0;
    }
    wrapped
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_cvar::CvarRegistry;
    use etgold_net::angle2short;

    /// One `CL_CreateCmd` frame of mouse motion.
    fn mouse_frame(state: &mut InputState, delta: Vec2, settings: &InputSettings) {
        state.pending_mouse = delta;
        let _ = state.create_cmd(settings, 16);
    }

    #[test]
    fn mouse_delta_updates_angles_without_clamping_pitch() {
        let mut state = InputState::default();
        let settings = InputSettings {
            sensitivity: 2.0,
            m_pitch: 0.022,
            m_yaw: 0.022,
            cl_mouse_accel: 0.0,
            raw_input: true,
            invert_y: false,
            ..InputSettings::default()
        };

        mouse_frame(&mut state, Vec2::new(100.0, 50.0), &settings);
        let expected_pitch = 50.0 * 0.022 * 2.0;
        let expected_yaw = -100.0 * 0.022 * 2.0;
        assert!((state.view_angles_deg[0] - expected_pitch).abs() < 1e-4);
        assert!((state.view_angles_deg[1] - expected_yaw).abs() < 1e-4);

        // `cl.viewangles[PITCH]` is never clamped by client input; pmove owns the limit.
        let before = state.view_angles_deg[0];
        for _ in 0..2 {
            mouse_frame(&mut state, Vec2::new(0.0, 1_250.0), &settings);
        }
        assert!((state.view_angles_deg[0] - (before + 2_500.0 * 0.022 * 2.0)).abs() < 1e-3);
        assert!(state.view_angles_deg[0] > 89.0);
    }

    /// `PM_UpdateViewAngles` pitch clamp (`bg_pmove.c`), reproduced to check the client keeps
    /// the full `±16000` range reachable whatever `ps.delta_angles[PITCH]` holds.
    fn pmove_pitch(cmd_pitch: i32, delta: &mut i32) -> f32 {
        let mut temp = (cmd_pitch + *delta) as i16;
        if temp > 16000 {
            *delta = 16000 - cmd_pitch;
            temp = 16000;
        } else if temp < -16000 {
            *delta = -16000 - cmd_pitch;
            temp = -16000;
        }
        etgold_net::short2angle(temp)
    }

    #[test]
    fn usercmd_pitch_reaches_full_range_after_negative_delta_angles() {
        let settings = InputSettings {
            sensitivity: 1.0,
            ..InputSettings::default()
        };
        // Went prone looking straight down: pmove left `delta_angles[PITCH]` near -49 degrees.
        let mut delta = i32::from(angle2short(-49.0));
        let mut state = InputState {
            view_angles_deg: [87.0, 0.0, 0.0],
            ..InputState::default()
        };
        // Look further down for a while (stood back up): each frame adds 8.8 degrees of pitch.
        let mut view_pitch = 0.0;
        for _ in 0..30 {
            state.pending_mouse = Vec2::new(0.0, 400.0);
            let cmd = state.create_cmd(&settings, 8);
            view_pitch = pmove_pitch(cmd.angles[0], &mut delta);
        }
        assert!(
            (view_pitch - etgold_net::short2angle(16000)).abs() < 0.01,
            "downward look must reach +87.89 degrees, got {view_pitch}"
        );
        // And straight back up to the top limit.
        for _ in 0..60 {
            state.pending_mouse = Vec2::new(0.0, -400.0);
            let cmd = state.create_cmd(&settings, 8);
            view_pitch = pmove_pitch(cmd.angles[0], &mut delta);
        }
        assert!(
            (view_pitch - etgold_net::short2angle(-16000)).abs() < 0.01,
            "upward look must reach -87.89 degrees, got {view_pitch}"
        );
    }

    #[test]
    fn cgame_zoom_sensitivity_scales_mouse_turning() {
        let settings = InputSettings {
            sensitivity: 2.0,
            cl_mouse_accel: 0.5,
            ..InputSettings::default()
        };
        let turn = |scale: f32| {
            let mut state = InputState {
                cgame_sensitivity: scale,
                ..InputState::default()
            };
            state.pending_mouse = Vec2::new(-100.0, 0.0);
            let _ = state.create_cmd(&settings, 8);
            state.view_angles_deg[1]
        };
        let full = turn(1.0);
        assert!(full > 0.0);
        assert!((turn(0.25) - full * 0.25).abs() < 1e-3);
        assert_eq!(turn(0.0), 0.0);
        assert!((turn(f32::NAN) - full).abs() < 1e-4);

        let p =
            InputState::scale_mouse_params(InputState::mouse_params(&settings, false, true), 0.5);
        assert!((p.sensitivity - 1.0).abs() < 1e-6);
        assert!((p.accel - 0.25).abs() < 1e-6);
    }

    #[test]
    fn build_user_cmd_maps_actions_axes_and_angles() {
        let mut state = InputState {
            view_angles_deg: [15.0, 90.0, 0.0],
            selected_weapon: 3,
            ..InputState::default()
        };
        for action in [
            "+forward",
            "+moveleft",
            "+moveup",
            "+attack",
            "+sprint",
            "+leanleft",
            "+reload",
        ] {
            state.buttons.key_down(action, Some("K"));
        }

        let cmd = state.build_user_cmd(12_345, &InputSettings::default());
        assert_eq!(cmd.server_time, 12_345);
        assert_eq!(cmd.forward_move, 127);
        assert_eq!(cmd.right_move, -127);
        assert_eq!(cmd.up_move, 127);
        assert_eq!(cmd.weapon, 3);
        assert_ne!(cmd.buttons & buttons::BUTTON_ATTACK, 0);
        assert_ne!(cmd.buttons & buttons::BUTTON_SPRINT, 0);
        assert_ne!(cmd.wbuttons & buttons::WBUTTON_LEANLEFT, 0);
        assert_ne!(cmd.wbuttons & buttons::WBUTTON_RELOAD, 0);
        assert_eq!(cmd.angles[0], i32::from(angle2short(15.0) as u16));
        assert_eq!(cmd.angles[1], i32::from(angle2short(90.0) as u16));
        assert_eq!(cmd.angles[2], 0);
    }

    #[test]
    fn tapped_button_reaches_one_usercmd() {
        let mut state = InputState::default();
        state.buttons.key_down("+attack", Some("MOUSE1"));
        state.buttons.key_up("-attack", Some("MOUSE1"));
        assert!(!state.buttons.is_active("+attack"));
        let settings = InputSettings::default();
        assert_ne!(
            state.build_user_cmd(1, &settings).buttons & buttons::BUTTON_ATTACK,
            0
        );
        state.buttons.clear_was_pressed();
        assert_eq!(
            state.build_user_cmd(2, &settings).buttons & buttons::BUTTON_ATTACK,
            0
        );
    }

    #[test]
    fn create_cmd_m_filter_halves_mouse_spike() {
        let settings = InputSettings {
            sensitivity: 1.0,
            m_filter: true,
            ..InputSettings::default()
        };
        let mut state = InputState {
            pending_mouse: Vec2::new(-100.0, 0.0),
            ..InputState::default()
        };
        state.create_cmd(&settings, 8);
        // Half of 100 counts * 0.022 deg.
        assert!((state.view_angles_deg[1] - 1.1).abs() < 1e-4);
        state.create_cmd(&settings, 8);
        assert!((state.view_angles_deg[1] - 2.2).abs() < 1e-4);

        let unfiltered = InputSettings {
            sensitivity: 1.0,
            ..InputSettings::default()
        };
        let mut state = InputState {
            pending_mouse: Vec2::new(-100.0, 0.0),
            ..InputState::default()
        };
        state.create_cmd(&unfiltered, 8);
        assert!((state.view_angles_deg[1] - 2.2).abs() < 1e-4);
        assert_eq!(state.pending_mouse, Vec2::ZERO);
    }

    #[test]
    fn create_cmd_keyboard_turning_and_strafe() {
        let settings = InputSettings::default();
        let mut state = InputState::default();
        state.buttons.key_down("+left", Some("LEFTARROW"));
        state.create_cmd(&settings, 8);
        assert!((state.view_angles_deg[1] - 1.12).abs() < 1e-4);

        // +speed with cl_run 1 walks and turns 1.5x faster.
        state.buttons.key_down("+speed", Some("ALT"));
        let cmd = state.create_cmd(&settings, 8);
        assert!((state.view_angles_deg[1] - (1.12 + 1.68)).abs() < 1e-4);
        assert_ne!(cmd.buttons & buttons::BUTTON_WALKING, 0);

        // +strafe turns +left into a side move instead of turning.
        let mut state = InputState::default();
        state.buttons.key_down("+strafe", Some("ALT"));
        state.buttons.key_down("+left", Some("LEFTARROW"));
        let cmd = state.create_cmd(&settings, 8);
        assert_eq!(state.view_angles_deg[1], 0.0);
        assert_eq!(cmd.right_move, -127);
    }

    #[test]
    fn create_cmd_double_tap_lean_sets_dt_value() {
        let settings = InputSettings {
            cl_doubletapdelay: 250,
            ..InputSettings::default()
        };
        let mut state = InputState {
            server_time_ms: 10_000,
            ..InputState::default()
        };
        let mut now = 10_000;
        let mut frame = |state: &mut InputState| {
            now += 8;
            state.advance_frame_time(now);
            let msec = state.frame_msec;
            let cmd = state.create_cmd(&settings, msec);
            state.buttons.clear_was_pressed();
            cmd.double_tap
        };
        frame(&mut state);
        state.buttons.key_down("+leanleft", Some("Q"));
        assert_eq!(frame(&mut state), movement::DT_NONE);
        state.buttons.key_up("-leanleft", Some("Q"));
        assert_eq!(frame(&mut state), movement::DT_NONE);
        state.buttons.key_down("+leanleft", Some("Q"));
        assert_eq!(frame(&mut state), movement::DT_LEANLEFT);
    }

    #[test]
    fn activate_turns_strafe_into_lean() {
        let mut state = InputState::default();
        state.buttons.key_down("+activate", Some("F"));
        state.buttons.key_down("+moveright", Some("D"));
        let cmd = state.build_user_cmd(1, &InputSettings::default());
        assert_eq!(cmd.right_move, 0);
        assert_ne!(cmd.wbuttons & buttons::WBUTTON_LEANRIGHT, 0);
    }

    #[test]
    fn frame_time_uses_integer_msec() {
        let mut state = InputState::default();
        state.advance_frame_time(1_000);
        assert_eq!(state.frame_msec, 0);
        for step in 1..=5 {
            state.advance_frame_time(1_000 + step * 8);
            assert_eq!(state.frame_msec, 8);
        }
        assert_eq!(state.server_time_ms, 40);
    }

    #[test]
    fn analog_stick_moves_usercmd_proportionally() {
        let settings = InputSettings::default();
        let mut state = InputState::default();
        state.joystick_axes[1] = movement::apply_deadzone(-0.625, settings.joy.threshold);
        let cmd = state.create_cmd(&settings, 8);
        assert!(
            (60..=66).contains(&cmd.forward_move),
            "{}",
            cmd.forward_move
        );
        state.joystick_axes[1] = movement::apply_deadzone(-1.0, settings.joy.threshold);
        assert_eq!(state.create_cmd(&settings, 8).forward_move, 127);
    }

    #[test]
    fn center_view_levels_pitch_against_delta_angles() {
        let mut state = InputState::default();
        state.view_angles_deg[0] = 37.0;
        state.center_view(-12.5);
        assert!((state.view_angles_deg[0] - 12.5).abs() < f32::EPSILON);
    }

    #[test]
    fn invert_y_uses_m_pitch_sign_without_double_inversion() {
        let mut cvars = CvarRegistry::new();
        cvars
            .register_f32("m_pitch", -0.025, etgold_cvar::CvarFlags::ARCHIVE)
            .unwrap();

        let mut settings = InputSettings::default();
        settings.sync_from_cvars(&cvars);
        assert!(
            settings.invert_y,
            "negative m_pitch must sync invert_y=true"
        );
        assert!((settings.m_pitch + 0.025).abs() < 1e-6);

        // Moving mouse downward (+Y) with negative m_pitch must pitch negative (up) ONCE,
        // never double-inverting back to positive.
        let mut state = InputState::default();
        mouse_frame(&mut state, Vec2::new(0.0, 100.0), &settings);
        assert!(
            state.view_angles_deg[0] < 0.0,
            "expected inverted pitch < 0, got {}",
            state.view_angles_deg[0]
        );

        // Disabling invert_y flips m_pitch positive while preserving custom magnitude.
        settings.set_invert_y(false);
        assert!(!settings.invert_y);
        assert!((settings.m_pitch - 0.025).abs() < 1e-6);
        let mut state_normal = InputState::default();
        mouse_frame(&mut state_normal, Vec2::new(0.0, 100.0), &settings);
        assert!(
            state_normal.view_angles_deg[0] > 0.0,
            "expected normal pitch > 0, got {}",
            state_normal.view_angles_deg[0]
        );

        // Re-enabling invert_y flips m_pitch negative again.
        settings.set_invert_y(true);
        assert!(settings.invert_y);
        assert!((settings.m_pitch + 0.025).abs() < 1e-6);
    }
}

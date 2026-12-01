//! Player body angles: `AngleSubtract`, `AngleMod`, `CG_SwingAngles` and `CG_PlayerAngles`.

use glam::Vec3;

/// `AngleSubtract`.
#[must_use]
pub fn angle_subtract(a1: f32, a2: f32) -> f32 {
    let mut a = a1 - a2;
    while a > 180.0 {
        a -= 360.0;
    }
    while a < -180.0 {
        a += 360.0;
    }
    a
}

/// `AngleMod`.
#[must_use]
pub fn angle_mod(a: f32) -> f32 {
    (360.0 / 65536.0) * (((a * (65536.0 / 360.0)) as i32) & 65535) as f32
}

/// Swing state (`qfalse`, `SWING_RIGHT` (= `qtrue`), `SWING_LEFT`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Swing {
    /// Not swinging.
    #[default]
    None,
    /// Swinging right (also `qtrue`).
    Right,
    /// Swinging left.
    Left,
}

/// `CG_SwingAngles` with `frametime_ms` = `cg.frametime`.
pub fn swing_angles(
    destination: f32,
    swing_tolerance: f32,
    clamp_tolerance: f32,
    speed: f32,
    frametime_ms: f32,
    angle: &mut f32,
    swinging: &mut Swing,
) {
    if *swinging == Swing::None {
        let swing = angle_subtract(*angle, destination);
        if swing > swing_tolerance || swing < -swing_tolerance {
            *swinging = Swing::Right;
        }
    }
    if *swinging == Swing::None {
        return;
    }
    let swing = angle_subtract(destination, *angle);
    let scale = (swing.abs() * 0.05).max(0.5);
    if swing >= 0.0 {
        let mut mv = frametime_ms * scale * speed;
        if mv >= swing {
            mv = swing;
            *swinging = Swing::None;
        } else {
            *swinging = Swing::Left;
        }
        *angle = angle_mod(*angle + mv);
    } else {
        let mut mv = frametime_ms * scale * -speed;
        if mv <= swing {
            mv = swing;
            *swinging = Swing::None;
        } else {
            *swinging = Swing::Right;
        }
        *angle = angle_mod(*angle + mv);
    }
    let swing = angle_subtract(destination, *angle);
    if swing > clamp_tolerance {
        *angle = angle_mod(destination - (clamp_tolerance - 1.0));
    } else if swing < -clamp_tolerance {
        *angle = angle_mod(destination + (clamp_tolerance - 1.0));
    }
}

/// Inputs for [`PlayerAngles::update`] (from `entityState_t` / `centity_t`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PlayerAngleInput {
    /// Interpolated view angles (`lerpAngles`).
    pub view_angles: Vec3,
    /// `entityState_t::angles2[YAW]` (movement direction offset).
    pub move_yaw: f32,
    /// Legs are in an idle movetype (`ANIM_MT_IDLE` / `IDLECR`).
    pub idle: bool,
    /// Legs animation name contains `strafe`.
    pub strafing: bool,
    /// `EF_FIRING`.
    pub firing: bool,
    /// `EF_DEAD` / `EF_MOUNTEDTANK`.
    pub locked: bool,
    /// `EF_PRONE`.
    pub prone: bool,
    /// `cg_swingSpeed` (default `0.1`, clamped to `0.1..=0.3`).
    pub swing_speed: f32,
    /// Frame time in ms.
    pub frametime_ms: f32,
}

/// Persistent `CG_PlayerAngles` yaw/pitch swing state.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PlayerAngles {
    /// Legs yaw (degrees).
    pub legs_yaw: f32,
    /// Legs swing state (drives turn animations).
    pub legs_yawing: Swing,
    /// Torso yaw (degrees).
    pub torso_yaw: f32,
    /// Torso yaw swing state.
    pub torso_yawing: Swing,
    /// Torso pitch (degrees).
    pub torso_pitch: f32,
    /// Torso pitch swing state.
    pub torso_pitching: Swing,
}

impl PlayerAngles {
    /// `CG_PlayerAngles` yaw/pitch part; returns `(legs_angles, torso_angles, head_angles)` in
    /// absolute degrees.
    pub fn update(&mut self, input: &PlayerAngleInput) -> (Vec3, Vec3, Vec3) {
        let mut head = input.view_angles;
        head.y = angle_mod(head.y);
        let mut legs = Vec3::ZERO;
        let mut torso = Vec3::ZERO;
        if !input.idle {
            self.torso_yawing = Swing::Right;
            self.torso_pitching = Swing::Right;
            self.legs_yawing = Swing::Right;
        } else if input.firing {
            self.torso_yawing = Swing::Right;
            self.torso_pitching = Swing::Right;
        }
        if input.locked {
            legs.y = head.y;
            torso.y = head.y;
            self.legs_yaw = head.y;
            self.torso_yaw = head.y;
        } else {
            let speed = input.swing_speed.clamp(0.1, 0.3);
            let legs_dest = head.y + input.move_yaw;
            let (torso_dest, clamp) = if input.firing {
                (head.y, 60.0)
            } else {
                (head.y + 0.35 * input.move_yaw, 90.0)
            };
            let ft = input.frametime_ms;
            swing_angles(
                torso_dest,
                25.0,
                clamp,
                speed,
                ft,
                &mut self.torso_yaw,
                &mut self.torso_yawing,
            );
            if input.idle {
                // Preserve `self.legs_yawing` across frames so once the view yaw exceeds the 20°
                // tolerance, `swing_angles` completes the turn smoothly to `legs_dest` instead of
                // strobing between idle and TURNLEFT/TURNRIGHT at the 20° boundary.
                swing_angles(
                    legs_dest,
                    20.0,
                    150.0,
                    0.5 * speed,
                    ft,
                    &mut self.legs_yaw,
                    &mut self.legs_yawing,
                );
            } else if input.strafing {
                self.legs_yawing = Swing::None;
                swing_angles(
                    head.y,
                    0.0,
                    150.0,
                    speed,
                    ft,
                    &mut self.legs_yaw,
                    &mut self.legs_yawing,
                );
            } else if self.legs_yawing != Swing::None {
                swing_angles(
                    legs_dest,
                    0.0,
                    150.0,
                    speed,
                    ft,
                    &mut self.legs_yaw,
                    &mut self.legs_yawing,
                );
            } else {
                swing_angles(
                    legs_dest,
                    40.0,
                    150.0,
                    speed,
                    ft,
                    &mut self.legs_yaw,
                    &mut self.legs_yawing,
                );
            }
            torso.y = self.torso_yaw;
            legs.y = self.legs_yaw;
        }
        let pitch_dest = if head.x > 180.0 {
            (-360.0 + head.x) * 0.75
        } else {
            head.x * 0.75
        };
        if input.prone {
            torso.x = legs.x - 3.0;
        } else {
            swing_angles(
                pitch_dest,
                15.0,
                30.0,
                0.1,
                input.frametime_ms,
                &mut self.torso_pitch,
                &mut self.torso_pitching,
            );
            torso.x = self.torso_pitch;
        }
        (legs, torso, head)
    }
}

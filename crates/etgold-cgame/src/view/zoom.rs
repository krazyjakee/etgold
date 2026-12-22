//! Binocular / scope zoom and `CG_CalcFov`.

use super::*;

impl ViewState {
    /// `CG_AdjustZoomVal`.
    pub fn adjust_zoom_val(&mut self, val: f32, zoom_out: f32, zoom_in: f32) {
        self.zoom_val = (self.zoom_val + val).min(zoom_out).max(zoom_in);
    }

    fn zoom_step(&mut self, weapon: i32, step: f32) {
        // FG42 scope is `WEAPON_TYPE_SMG` and has no adjustable zoom.
        if weapon_has_all_types(weapon, WEAPON_TYPE_SCOPED | WEAPON_TYPE_RIFLE) {
            let (out, inn) = WeaponId::from_i32(weapon).map_or((0.0, 0.0), zoom_limits);
            self.adjust_zoom_val(step, out, inn);
        } else if self.zoomed_binoc {
            let (out, inn) = zoom_limits(WeaponId::Binoculars);
            self.adjust_zoom_val(step, out, inn);
        }
    }

    /// `zoomin` (`CG_ZoomIn_f`): narrow the scope by `cg_zoomStepSniper`. `weapon` is the local
    /// entity's weapon.
    pub fn zoom_in(&mut self, weapon: i32) {
        self.zoom_step(weapon, -self.settings.zoom_step_sniper);
    }

    /// `zoomout` (`CG_ZoomOut_f`).
    pub fn zoom_out(&mut self, weapon: i32) {
        self.zoom_step(weapon, self.settings.zoom_step_sniper);
    }

    /// `CG_ZoomRequired`: with `cg_useWeapsForZoom`, `weapnext` / `weapprev` zoom while zoomed.
    pub fn zoom_required(
        &mut self,
        is_next_weap: bool,
        use_weaps_for_zoom: i32,
        weapon: i32,
    ) -> bool {
        if self.zoom_val == 0.0 {
            return false;
        }
        let (zoom_in_mode, zoom_out_mode) = if is_next_weap { (1, 2) } else { (2, 1) };
        if use_weaps_for_zoom == zoom_in_mode {
            self.zoom_in(weapon);
            return true;
        }
        if use_weaps_for_zoom == zoom_out_mode {
            self.zoom_out(weapon);
            return true;
        }
        false
    }

    fn clear_zoom(&mut self) {
        self.zoomed_binoc = false;
        self.zoomed = false;
        self.zoom_time = 0;
        self.zoom_val = 0.0;
    }

    /// `CG_Zoom`: enter / leave binocular (`EF_ZOOMING`) and scope zoom.
    pub fn update_zoom(&mut self, input: &ViewInput<'_>, third_person: bool) {
        if input.seat_hides_weapon {
            self.weapzoom = WeapZoom::default();
        }
        if third_person || input.seat_hides_weapon {
            self.clear_zoom();
            return;
        }
        let following = is_following(input.snap_ps) || input.demo_playback;
        let (weapon, e_flags) = if following {
            (input.snap_ps.weapon, input.snap_ps.e_flags)
        } else {
            (input.weapon_select, input.ps.e_flags)
        };
        let zooming =
            EntityFlags::from_bits_truncate(e_flags as u32).contains(EntityFlags::ZOOMING);
        if i32::from(input.ps.stats[STAT_HEALTH]) <= 0 && !is_following(input.snap_ps) {
            self.clear_zoom();
        } else if zooming {
            self.zoomed = false;
            if self.zoomed_binoc {
                return;
            }
            let (out, inn) = zoom_limits(WeaponId::Binoculars);
            self.zoomed_binoc = true;
            self.zoom_time = input.time;
            self.zoom_val = self.settings.zoom_default_sniper.clamp(inn, out);
        } else if weapon_entry(weapon).kind & WEAPON_TYPE_SCOPED != 0 {
            self.zoomed_binoc = false;
            if self.zoomed {
                return;
            }
            let (out, inn) = WeaponId::from_i32(weapon).map_or((0.0, 0.0), zoom_limits);
            self.zoomed = true;
            self.zoom_time = input.time;
            self.zoom_val = self.settings.zoom_default_sniper.clamp(inn, out);
        } else if self.zoomed_binoc || self.zoomed {
            self.zoomed_binoc = false;
            self.zoomed = false;
            self.zoom_time = input.time;
            self.zoom_val = 0.0;
        } else if !following {
            self.zoom_val = 0.0;
        }
    }

    /// `CG_WeapzoomAllowed_f`: not while scoped / binocular zoomed, on a mounted or set MG, an
    /// AA gun or a tank.
    #[must_use]
    pub fn weapzoom_allowed(&self, snap: &PlayerState) -> bool {
        !(self.zoomed || self.zoomed_binoc || self.zoom_val != 0.0)
            && snap.persistant[PERS_HWEAPON_USE] == 0
            && !eflags(snap).intersects(
                EntityFlags::MG42_ACTIVE | EntityFlags::AAGUN_ACTIVE | EntityFlags::MOUNTEDTANK,
            )
            && !weapon_has_all_types(snap.weapon, WEAPON_TYPE_MG | WEAPON_TYPE_SET)
    }

    /// `+weapzoom` / `-weapzoom` / `toggleweapzoom` (`CG_WeapzoomDown_f` / `Up_f` /
    /// `CG_ToggleWeapzoom_f`).
    pub fn weapzoom_command(&mut self, command: &str, snap: &PlayerState) {
        match command {
            "+weapzoom" if self.weapzoom_allowed(snap) => self.weapzoom.active = true,
            "-weapzoom" => self.weapzoom.active = false,
            "toggleweapzoom" if self.weapzoom_allowed(snap) => {
                self.weapzoom.active = !self.weapzoom.active;
            }
            _ => {}
        }
    }

    /// `CG_CalcFov`'s ET:Legacy `+weapzoom` block: lerps `fov_x` to `cg_weapzoomFov` over
    /// `cg_weapzoomInTimeMs` (back over `cg_weapzoomOutTimeMs`); returns `cg.weapzoomLerp`.
    fn apply_weapzoom(&mut self, snap: &PlayerState, time: i32, fov_x: &mut f32) -> f32 {
        let s = self.settings;
        let allowed = self.weapzoom_allowed(snap);
        let w = &mut self.weapzoom;
        let mut lerp = 0.0;
        if allowed {
            let target = if s.developer {
                s.weapzoom_fov
            } else {
                s.weapzoom_fov.clamp(75.0, 160.0)
            };
            let mut frac = 1.0;
            if w.active != w.was_active {
                w.start_fov = if w.active || w.current_fov <= 0.0 {
                    *fov_x
                } else {
                    w.current_fov
                };
                w.start_valid = true;
                w.time = time;
                w.was_active = w.active;
                frac = 0.0;
            }
            if w.start_valid {
                let duration = if w.active {
                    s.weapzoom_in_time_ms
                } else {
                    s.weapzoom_out_time_ms
                };
                if duration > 0 {
                    frac = ((time - w.time) as f32 / duration as f32).clamp(0.0, 1.0);
                }
                lerp = if w.active { frac } else { 1.0 - frac };
                if frac < 1.0 {
                    let end = if w.active { target } else { *fov_x };
                    *fov_x = w.start_fov + frac * (end - w.start_fov);
                    w.current_fov = *fov_x;
                } else if w.active {
                    *fov_x = target;
                    w.start_fov = target;
                    w.current_fov = target;
                } else {
                    w.start_valid = false;
                    w.current_fov = *fov_x;
                }
            }
        } else {
            w.start_valid = false;
        }
        w.lerp = lerp;
        lerp
    }

    /// `CG_CalcFov` (with ET:Legacy `+weapzoom`): returns `(fov_x, fov_y, underwater)` and updates
    /// [`Self::zoom_sensitivity`].
    pub fn calc_fov(
        &mut self,
        input: &ViewInput<'_>,
        third_person: bool,
        view_origin: Vec3,
        world: Option<&CompositeWorld<'_>>,
    ) -> (f32, f32, bool) {
        self.calc_fov_with(
            input,
            third_person,
            view_origin,
            world.map(ViewWorld::Composite),
        )
    }

    pub(super) fn calc_fov_with(
        &mut self,
        input: &ViewInput<'_>,
        third_person: bool,
        view_origin: Vec3,
        world: Option<ViewWorld<'_, '_>>,
    ) -> (f32, f32, bool) {
        self.update_zoom(input, third_person);
        let ps = input.ps;
        let snap = input.snap_ps;
        let s = self.settings;

        let mut fov_x = 0.0;
        if ps.pm_type != PM_INTERMISSION {
            fov_x = if s.developer {
                s.fov
            } else {
                s.fov.clamp(FOV_MIN, FOV_MAX)
            };
            if !third_person || s.developer {
                let zoom_fov = if self.zoom_val != 0.0 {
                    self.zoom_val.clamp(1.0, 160.0)
                } else {
                    self.last_fov
                };
                let f = (input.time - self.zoom_time) as f32 / ZOOM_TIME;
                if self.zoomed_binoc {
                    if f <= 1.0 {
                        fov_x += f * (zoom_fov - fov_x);
                    } else {
                        fov_x = zoom_fov;
                    }
                    self.last_fov = fov_x;
                } else if self.zoomed {
                    fov_x = self.zoom_val;
                    self.last_fov = fov_x;
                } else if f <= 1.0 {
                    fov_x = zoom_fov + f * (fov_x - zoom_fov);
                }
            }
        }

        if !third_person {
            if snap.persistant[PERS_HWEAPON_USE] != 0
                || weapon_has_all_types(snap.weapon, WEAPON_TYPE_MG | WEAPON_TYPE_SET)
            {
                fov_x = MOUNTED_MG_FOV;
            } else if eflags(snap).contains(EntityFlags::MOUNTEDTANK) {
                fov_x = MOUNTED_TANK_FOV;
            }
        }
        let weapzoom_lerp = if ps.pm_type == PM_INTERMISSION {
            0.0
        } else {
            self.apply_weapzoom(snap, input.time, &mut fov_x)
        };
        if ps.pm_type == PM_INTERMISSION {
            fov_x = 90.0;
        }

        let (mut fov_x, mut fov_y) = hor_plus_fov(fov_x, s.viewport_width, s.viewport_height);

        // `CG_PointContents(vieworg, -1)`: the world and brush entities (moving water).
        let underwater = world.is_some_and(|w| {
            w.point_contents(view_origin) & (CONTENTS_WATER | CONTENTS_SLIME | CONTENTS_LAVA) != 0
        });
        if underwater {
            let phase = input.time as f32 / 1000.0 * WAVE_FREQUENCY * 2.0 * PI;
            let v = WAVE_AMPLITUDE * phase.sin();
            fov_x += v;
            fov_y -= v;
        }

        let snap_pm = PmFlags::from_bits_truncate(snap.pm_flags as u32);
        self.zoom_sensitivity = if snap.pm_type == PM_FREEZE
            || (snap.pm_type == PM_DEAD && snap_pm.contains(PmFlags::LIMBO))
            || snap_pm.contains(PmFlags::TIME_LOCKPLAYER)
        {
            0.0
        } else if !self.zoomed_binoc {
            if self.zoom_val != 0.0 {
                s.scoped_sensitivity_scaler * (self.zoom_val / 90.0)
            } else {
                1.0
            }
        } else {
            fov_y / 75.0
        };
        // `cg_weapzoomSensitivityScale` / `cg_weapzoomSensitivityOverride` (`cg_view.c`).
        if weapzoom_lerp > 0.0 {
            let base = s.fov;
            let zoom_fov = if self.weapzoom.current_fov > 0.0 {
                self.weapzoom.current_fov
            } else {
                s.weapzoom_fov
            };
            let fov_scale = if base > 0.0 && zoom_fov > 0.0 {
                (zoom_fov * 0.5).to_radians().tan() / (base * 0.5).to_radians().tan()
            } else {
                1.0
            };
            let target = if s.weapzoom_sensitivity_override > 0.0 {
                s.weapzoom_sensitivity_override
            } else {
                s.weapzoom_sensitivity_scale.max(0.0) * fov_scale
            };
            self.zoom_sensitivity *= 1.0 + weapzoom_lerp * (target - 1.0);
        }

        (fov_x, fov_y, underwater)
    }
}

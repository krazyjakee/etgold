//! `CG_Missile`: landmine visibility, marker flags, team skins and projectile orientation.

use bevy::prelude::*;
use etgold_cgame::{Team as CgTeam, WeaponId, angles_to_axis};
use etgold_models::WeaponFile;
use etgold_net::{EntityState, TrajectoryType};

use super::CONSTRUCTION_SHADER;
use super::ET_FLAMEBARREL;
use super::anim::FrameAnim;
use super::assets::LiveVisualRef;
use super::model_rotation;
use super::sync::FrameView;
use super::sync::SyncedEntity;
use super::sync::VisualExtras;
use crate::render::et_to_bevy_pos;
use crate::render::models::et_axis_to_bevy_rotation;
use crate::render::weapons::WeaponAssetCache;
use crate::render::weapons::WeaponAssets;
use crate::vfx::arty_flight::ShellView;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Arc;

/// Minimum Battle Sense skill level (`SK_BATTLE_SENSE`) required for trap-awareness enemy
/// landmine detection in W:ET (`CG_Missile`).
pub const BATTLE_SENSE_MINE_REVEAL_LEVEL: u8 = 4;
/// Proximity radius (Quake units) within which Battle Sense Level 4 reveals enemy landmines
/// (`distSquared > Square(256)` hides them).
pub const BATTLE_SENSE_MINE_REVEAL_DIST: f32 = 256.0;
/// `CG_DrawMineMarkerFlag`: 20 frame flag loop at 20 fps.
pub(super) const MINE_FLAG_FRAMES: i32 = 20;
pub(super) const MINE_FLAG_FRAME_MS: i32 = 50;
/// `cgs.media.flamebarrel`.
pub(super) const FLAMEBARREL_MODEL: &str = "models/furniture/barrel/barrel_a.md3";
// `weapon_t` numbers matched in `CG_Missile` / `CG_AddPlayerWeapon`.
pub(super) const WP_DYNAMITE: i32 = WeaponId::Dynamite.as_i32();
pub(super) const WP_MAPMORTAR: i32 = WeaponId::MapMortar.as_i32();
pub(super) const WP_LANDMINE: i32 = WeaponId::Landmine.as_i32();
pub(super) const WP_SATCHEL: i32 = WeaponId::Satchel.as_i32();
const WP_MORTAR: i32 = WeaponId::Mortar.as_i32();
const WP_GPG40: i32 = WeaponId::Gpg40.as_i32();
pub(super) const WP_M7: i32 = WeaponId::M7.as_i32();
pub(super) const WP_MORTAR_SET: i32 = WeaponId::MortarSet.as_i32();
const WP_MORTAR2: i32 = WeaponId::Mortar2.as_i32();
pub(super) const WP_MORTAR2_SET: i32 = WeaponId::Mortar2Set.as_i32();

/// Team `.skin` for a missile / planted explosive (`CG_Missile`, `cg_ents.c:1363-1373`):
/// `missileAxisSkin` for Axis and `missileAlliedSkin` for Allies (#397).
#[must_use]
pub fn missile_team_skin(team_num: i32, file: &WeaponFile) -> Option<&str> {
    if team_num == CgTeam::Axis as i32 {
        file.missile_axis_skin.as_deref()
    } else if team_num == CgTeam::Allies as i32 {
        file.missile_allied_skin.as_deref()
    } else {
        None
    }
}

/// How `CG_Missile` draws a landmine for the current viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LandmineLook {
    /// Not drawn (unspotted armed enemy mine, or an ET:Legacy spectator).
    Hidden,
    /// The landmine model itself (unarmed, or a shoutcaster's unspotted enemy mine).
    Mine,
    /// The buried mine drawn with [`CONSTRUCTION_SHADER`]: a Covert Ops binoculars spot
    /// (`density - 1 == ps.clientNum`), or a Battle Sense trap-awareness reveal within
    /// [`BATTLE_SENSE_MINE_REVEAL_DIST`].
    Ghost,
    /// `CG_DrawMineMarkerFlag`: the team marker flag (`modModel 0` Allied / `1` Axis) replaces
    /// the mine for friendly and team-spotted armed mines.
    Flag,
}

/// The viewer side of [`landmine_look`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LandmineViewer {
    /// `cgs.clientinfo[cg.snap->ps.clientNum].team`: the followed player's team when
    /// spectating someone.
    pub team: i32,
    /// `SK_BATTLE_SENSE` level of the viewed player.
    pub battle_sense: u8,
    /// `cgs.clientinfo[cg.clientNum].shoutcaster` (ET:Legacy).
    pub shoutcaster: bool,
    /// ET:Legacy hides every landmine from non-shoutcaster spectators (`cg.clientNum` on
    /// `TEAM_SPECTATOR`); vanilla 2.60b shows them as the followed player sees them.
    pub spectator_hidden: bool,
}

/// `CG_Missile` landmine rules (`effect1Time` `1` = armed, `2` = triggered, `modelindex2` =
/// spotted by the viewer's team, `density - 1` = Covert Ops binoculars spotter).
#[must_use]
pub fn landmine_look(
    effect1_time: i32,
    mine_team: i32,
    spotted: bool,
    owned_by_viewer: bool,
    distance_to_viewer: f32,
    viewer: &LandmineViewer,
) -> LandmineLook {
    if viewer.spectator_hidden && !viewer.shoutcaster {
        return LandmineLook::Hidden;
    }
    if effect1_time != 1 {
        return LandmineLook::Mine;
    }
    if viewer.team == mine_team {
        return LandmineLook::Flag;
    }
    if owned_by_viewer {
        LandmineLook::Ghost
    } else if viewer.shoutcaster {
        if spotted {
            LandmineLook::Flag
        } else {
            LandmineLook::Mine
        }
    } else if spotted {
        LandmineLook::Flag
    } else if viewer.battle_sense >= BATTLE_SENSE_MINE_REVEAL_LEVEL
        && distance_to_viewer <= BATTLE_SENSE_MINE_REVEAL_DIST
    {
        LandmineLook::Ghost
    } else {
        LandmineLook::Hidden
    }
}

/// `CG_DrawMineMarkerFlag` flag model slot: `modModels[1]` for Axis mines, `[0]` otherwise.
#[must_use]
pub const fn mine_flag_slot(mine_team: i32) -> usize {
    if mine_team == CgTeam::Axis as i32 {
        1
    } else {
        0
    }
}

/// Orthonormal ET Z-up basis (`[forward, left, up]`) for a landmine marker flag
/// (`CG_DrawMineMarkerFlag`, #318): the server encodes `vectoangles(groundNormal)` in the mine's
/// angles so `axis[0]` is `groundNormal` (laying the mine disc flat), while the marker flag
/// stands upright with `axis[2] = groundNormal` and horizontal axes perpendicular to it.
#[must_use]
pub fn mine_flag_axis(angles_deg: glam::Vec3) -> glam::Mat3 {
    let up = angles_to_axis(angles_deg)
        .x_axis
        .normalize_or(glam::Vec3::Z);
    let (sy, cy) = angles_deg.y.to_radians().sin_cos();
    let ref_fwd = glam::Vec3::new(cy, sy, 0.0);
    let left = up.cross(ref_fwd);
    let left = if left.length_squared() > 1e-6 {
        left.normalize()
    } else {
        let fallback = if up.z.abs() < 0.9 {
            glam::Vec3::Z
        } else {
            glam::Vec3::X
        };
        up.cross(fallback).normalize()
    };
    let forward = left.cross(up).normalize();
    glam::Mat3::from_cols(forward, left, up)
}

/// Bevy rotation placing a landmine marker flag upright along the ground normal encoded in
/// `angles_deg` (`CG_DrawMineMarkerFlag`, #318).
#[must_use]
pub fn mine_flag_rotation(angles_deg: glam::Vec3) -> Quat {
    et_axis_to_bevy_rotation(mine_flag_axis(angles_deg))
}

/// Minimum squared magnitude for an ET-space travel direction vector to be considered non-zero.
const MIN_TRAVEL_LEN_SQ: f32 = 1e-6;

/// Whether `weapon` is a mortar shell (`CG_Missile` travel-direction alignment, #393).
#[must_use]
pub const fn is_mortar_weapon(weapon: i32) -> bool {
    matches!(
        weapon,
        WP_MAPMORTAR | WP_MORTAR | WP_MORTAR_SET | WP_MORTAR2 | WP_MORTAR2_SET
    )
}

/// Whether `weapon` is a rifle grenade (`WEAPON_TYPE_RIFLENADE`, `CG_LerpRifleGrenadeDir`, #393).
#[must_use]
pub const fn is_riflenade_weapon(weapon: i32) -> bool {
    matches!(weapon, WP_GPG40 | WP_M7)
}

/// Per-entity smoothed travel direction for airborne rifle grenades (`CG_LerpRifleGrenadeDir`,
/// #393): snaps to the new velocity vector whenever `pos.tr_time` changes (launch or bounce) and
/// smoothly tracks gravity curvature in 10 ms steps between bounces.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RifleGrenadeDirState {
    tr_time: i32,
    last_time_ms: i32,
    dir: glam::Vec3,
}

impl RifleGrenadeDirState {
    /// Updates the tracked ET-space unit travel direction and returns it (`None` when no valid
    /// travel vector has been observed).
    pub fn update(
        &mut self,
        tr_time: i32,
        now_ms: i32,
        velocity_et: glam::Vec3,
    ) -> Option<glam::Vec3> {
        const STEP_MS: i32 = 10;
        const STEP_FRAC: f32 = 0.1;
        const MAX_STEPS: i32 = 20;

        let target = (velocity_et.is_finite() && velocity_et.length_squared() > MIN_TRAVEL_LEN_SQ)
            .then(|| velocity_et.normalize());

        let has_dir = self.dir.is_finite() && self.dir.length_squared() > MIN_TRAVEL_LEN_SQ;
        if self.tr_time != tr_time || !has_dir {
            self.tr_time = tr_time;
            self.last_time_ms = now_ms;
            if let Some(target_dir) = target {
                self.dir = target_dir;
            }
        }

        let Some(target_dir) = target else {
            return (self.dir.is_finite() && self.dir.length_squared() > MIN_TRAVEL_LEN_SQ)
                .then(|| self.dir.normalize());
        };

        let elapsed = now_ms.saturating_sub(self.last_time_ms);
        if elapsed < 0 {
            self.last_time_ms = now_ms;
            return Some(self.dir);
        }
        if elapsed >= STEP_MS {
            let steps = (elapsed / STEP_MS).min(MAX_STEPS);
            for _ in 0..steps {
                let blended = self.dir * (1.0 - STEP_FRAC) + target_dir * STEP_FRAC;
                if blended.is_finite() && blended.length_squared() > MIN_TRAVEL_LEN_SQ {
                    self.dir = blended.normalize();
                } else {
                    self.dir = target_dir;
                    break;
                }
            }
            self.last_time_ms = now_ms;
        }
        Some(self.dir)
    }
}

/// Orthonormal ET Z-up basis (`[forward, left, up]`) whose local `+X` (`forward`) points along
/// `forward_et`, with an optional axial roll `spin_deg` around `forward_et` (matching Q3 /
/// ET:Legacy `RotateAroundDirection`, #393).
#[must_use]
pub fn missile_axis_from_forward(forward_et: glam::Vec3, spin_deg: f32) -> glam::Mat3 {
    let forward = if forward_et.is_finite() && forward_et.length_squared() > MIN_TRAVEL_LEN_SQ {
        forward_et.normalize()
    } else {
        glam::Vec3::Z
    };
    let ref_up = if forward.z.abs() < 0.99 {
        glam::Vec3::Z
    } else {
        glam::Vec3::X
    };
    let left_base = ref_up.cross(forward).normalize();
    let up_base = forward.cross(left_base).normalize();
    let (left, up) = if spin_deg.is_finite() && spin_deg != 0.0 {
        let (s, c) = spin_deg.to_radians().sin_cos();
        let left = (left_base * c + up_base * s).normalize();
        let up = forward.cross(left).normalize();
        (left, up)
    } else {
        (left_base, up_base)
    };
    glam::Mat3::from_cols(forward, left, up)
}

/// Picks a finite, non-zero ET-space travel direction vector from evaluated trajectory velocity,
/// falling back to `origin - pos.tr_base` (when allowed) and `pos.tr_delta`.
fn pick_travel_vector(
    velocity_et: glam::Vec3,
    state: Option<&EntityState>,
    origin_et: glam::Vec3,
    allow_origin_delta: bool,
) -> Option<glam::Vec3> {
    if velocity_et.is_finite() && velocity_et.length_squared() > MIN_TRAVEL_LEN_SQ {
        return Some(velocity_et);
    }
    if let Some(s) = state {
        if allow_origin_delta {
            let delta = origin_et - s.pos.tr_base;
            if delta.is_finite() && delta.length_squared() > MIN_TRAVEL_LEN_SQ {
                return Some(delta);
            }
        }
        if s.pos.tr_delta.is_finite() && s.pos.tr_delta.length_squared() > MIN_TRAVEL_LEN_SQ {
            return Some(s.pos.tr_delta);
        }
    }
    None
}

/// Computes the Bevy rotation for a missile entity (`CG_Missile`, #393).
///
/// Airborne mortar shells and rifle grenades align their local `+X` axis to their ET-space travel
/// direction (with smoothed direction tracking and bounce snaps for rifle grenades, and safe
/// fallbacks for unset or near-zero velocity/delta). Any other missile whose networked
/// `lerpAngles` are zero (stationary planted landmines, dynamite, satchels, rockets, grenades)
/// follows `CG_Missile`'s `VectorNormalize2(s1->pos.trDelta, ent.axis[0])` fallback to `+Z` up
/// with `RotateAroundDirection` spin (`cg.time / 4` airborne, `s1->time` stationary), standing
/// `landmine.md3`'s local `+X` height axis upright so buried / triggered mines (`origin.z -= 8`)
/// poke above the ground instead of sinking sideways below it. Missiles with explicit non-zero
/// `angles_deg` keep [`model_rotation`].
#[must_use]
pub fn missile_model_rotation(
    weapon: i32,
    angles_deg: glam::Vec3,
    origin_et: glam::Vec3,
    velocity_et: glam::Vec3,
    state: Option<&EntityState>,
    cg_time_ms: i32,
    riflenade_state: Option<&mut RifleGrenadeDirState>,
) -> Quat {
    let tr_type = state.map_or(TrajectoryType::Stationary, |s| s.pos.tr_type);
    let airborne = tr_type != TrajectoryType::Stationary;

    if is_riflenade_weapon(weapon) {
        let travel = pick_travel_vector(velocity_et, state, origin_et, false);
        let dir = if let Some(rg) = riflenade_state {
            let tr_time = state.map_or(0, |s| s.pos.tr_time);
            rg.update(tr_time, cg_time_ms, travel.unwrap_or(glam::Vec3::ZERO))
        } else {
            travel.map(glam::Vec3::normalize)
        };
        if let Some(dir) = dir {
            let spin = if airborne {
                cg_time_ms as f32 * 0.25
            } else {
                state.map_or(0.0, |s| s.time as f32)
            };
            return et_axis_to_bevy_rotation(missile_axis_from_forward(dir, spin));
        }
        return model_rotation(angles_deg);
    }

    if is_mortar_weapon(weapon) && airborne {
        let dir = pick_travel_vector(velocity_et, state, origin_et, true)
            .map(glam::Vec3::normalize)
            .or_else(|| {
                let angles_set = angles_deg.is_finite() && angles_deg.length_squared() > 1e-6;
                if angles_set {
                    None
                } else {
                    Some(glam::Vec3::Z)
                }
            });
        return match dir {
            Some(dir) => {
                let spin = cg_time_ms as f32 * 0.25;
                et_axis_to_bevy_rotation(missile_axis_from_forward(dir, spin))
            }
            None => model_rotation(angles_deg),
        };
    }

    let angles_set = angles_deg.is_finite() && angles_deg.length_squared() > MIN_TRAVEL_LEN_SQ;
    if !angles_set {
        let dir = state
            .map(|s| s.pos.tr_delta)
            .filter(|d| d.is_finite() && d.length_squared() > MIN_TRAVEL_LEN_SQ)
            .map_or(glam::Vec3::Z, glam::Vec3::normalize);
        let spin = if airborne {
            cg_time_ms as f32 * 0.25
        } else {
            state.map_or(0.0, |s| s.time as f32)
        };
        return et_axis_to_bevy_rotation(missile_axis_from_forward(dir, spin));
    }

    model_rotation(angles_deg)
}

/// `CG_Missile`: a projectile / planted explosive (`w`), as the viewer sees it.
pub(super) fn missile_visual<'a>(
    view: &FrameView<'a>,
    e: &SyncedEntity<'_>,
    w: i32,
    weapons: &mut WeaponAssetCache,
    weapon_assets: &'a mut Option<Arc<WeaponAssets>>,
    (seen_riflenades, rifle_dirs): (&mut HashSet<i32>, &mut HashMap<i32, RifleGrenadeDirState>),
    x: &mut VisualExtras,
) -> Option<(LiveVisualRef<'a>, Quat)> {
    let (ps, state, ent) = (view.ps, e.state, e.ent);
    let mut translation = e.translation;
    let mut look = LandmineLook::Mine;
    if w == WP_LANDMINE
        && let Some(ent) = ent
    {
        look = landmine_look(
            ent.state.effect1_time,
            ent.team_num,
            ent.state.modelindex2 != 0,
            ent.state.density - 1 == ps.client_num,
            e.origin.distance(ps.origin),
            &view.mine_viewer,
        );
        if look == LandmineLook::Hidden {
            return None;
        }
        // Armed / buried mines sit 8 units into the ground; the marker flag is raised back by
        // 8 (`CG_DrawMineMarkerFlag`).
        if matches!(ent.state.effect1_time, 1 | 2) && look != LandmineLook::Flag {
            translation.y -= 8.0;
        }
    }
    if w == WP_DYNAMITE {
        x.dynamite = Some(state.map_or(0, |s| s.effect1_time));
    }
    let assets = view
        .vfs
        .map(|vfs| &**weapon_assets.insert(weapons.weapon(vfs, w)));
    // Incoming artillery flies the visual arc of `vfx::arty_flight`.
    if let (Some(flights), Some(s)) = (view.arty, state) {
        match flights.view(e.num, e.e_type, w, s, view.cg_time_ms as f32) {
            ShellView::Arc { pos, vel } => {
                translation = et_to_bevy_pos(pos);
                x.bent_shell = Some(vel);
            }
            ShellView::Pending => return None,
            ShellView::Plain => {}
        }
    }
    x.translation = Some(translation);
    let riflenade_state = is_riflenade_weapon(w).then(|| {
        seen_riflenades.insert(e.num);
        rifle_dirs.entry(e.num).or_default()
    });
    let missile_rot = missile_model_rotation(
        w,
        e.angles_deg,
        e.origin,
        ent.map_or(glam::Vec3::ZERO, |e| e.velocity),
        state,
        view.cg_time_ms,
        riflenade_state,
    );
    let missile_rot = x.bent_shell.map_or(missile_rot, |vel| {
        let spin = view.cg_time_ms as f32 * 0.25;
        et_axis_to_bevy_rotation(missile_axis_from_forward(vel, spin))
    });
    let team = ent.map_or(0, |e| e.team_num);
    if look == LandmineLook::Flag
        && let Some(assets) = assets
    {
        return Some(
            match assets.file.mod_models[mine_flag_slot(team)].as_deref() {
                Some(flag) => {
                    x.frame_anim = Some(FrameAnim::Loop {
                        first: 0,
                        count: MINE_FLAG_FRAMES,
                        frame_ms: MINE_FLAG_FRAME_MS,
                        offset: state.map_or(0, |s| s.frame),
                        stop_at_end: false,
                        hold_last: false,
                        restart_token: 0,
                    });
                    (LiveVisualRef::model(flag), mine_flag_rotation(e.angles_deg))
                }
                None => (
                    LiveVisualRef::Missile {
                        path: assets.file.missile_model.as_deref(),
                        skin: missile_team_skin(team, &assets.file),
                        shader: None,
                    },
                    missile_rot,
                ),
            },
        );
    }
    let (path, skin) = if e.e_type == ET_FLAMEBARREL {
        (Some(FLAMEBARREL_MODEL), None)
    } else {
        (
            assets.and_then(|a| a.file.missile_model.as_deref()),
            assets.and_then(|a| missile_team_skin(team, &a.file)),
        )
    };
    let shader = (look == LandmineLook::Ghost).then_some(CONSTRUCTION_SHADER);
    Some((LiveVisualRef::Missile { path, skin, shader }, missile_rot))
}

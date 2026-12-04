//! Server-side player animation (ET:Legacy `bg_animation.c`): the player animation group and
//! script are loaded through the game VFS, and `legsAnim` / `torsoAnim` / their timers are driven
//! from the `Pmove`, death and revive call sites like `bg_pmove.c`, `g_combat.c` and
//! `g_weapon.c` do. `BG_PlayerStateToEntityState` copies them to the player entity together with
//! `angles2[YAW] = movementDir` and the `STAT_PS_FLAGS` lean bits.
//!
//! When the script is unavailable the animation fields stay 0 and clients keep animating native
//! players on their own (the client's no-server-animation fallback).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use etgold_models::animscript::{ANIM_TOGGLEBIT, PlayerAnimFrame, PlayerAnimSet};
use etgold_net::EntityState;
use etgold_physics::weapon::{
    ATTRIBUT_AKIMBO, FIRING_MODE_AUTOMATIC, FIRING_MODE_THROWABLE, WEAP_ALTSWITCHFROM,
    WEAP_ALTSWITCHTO, WEAP_DROP, WEAP_RAISE, WEAPON_TYPE_SCOPED, WEAPON_TYPE_SET,
};
use etgold_physics::{
    Buttons, ENTITYNUM_NONE, EV_FALL_DMG_10, EV_FALL_DMG_15, EV_FALL_DMG_25, EV_FALL_DMG_50,
    EV_FIRE_WEAPON, EV_FIRE_WEAPON_AAGUN, EV_FIRE_WEAPON_LASTSHOT, EV_FIRE_WEAPON_MG42,
    EV_FIRE_WEAPON_MOUNTEDMG42, EV_FIRE_WEAPONB, EV_JUMP, EntityFlags, MASK_PLAYERSOLID,
    MAX_PS_EVENTS, PERS_HWEAPON_USE, PmFlags, PmoveInput, PmovePlayerState, PmoveWorld,
    SURF_LADDER, WeaponState, weapon_entry,
};
use glam::Vec3;

use super::NativeVehicleGameHost;
use crate::game_abi::GameEngineBridge;
use crate::vehicles::player::NativePlayer;

/// `stats[STAT_PS_FLAGS]` (ET:Legacy lean bits, copied into `constantLight`).
const STAT_PS_FLAGS: usize = 6;
/// Largest animation group / include / script file read from the VFS.
const MAX_ANIM_FILE_BYTES: usize = 1 << 20;
/// `PM_Footsteps` midair probe: 25 units down along the view's up axis.
const MIDAIR_PROBE: f32 = 25.0;
/// `PM_Footsteps` ladder peek probe: from 45 units above the eye, 20 units forward.
const LADDER_PEEK_RAISE: f32 = 45.0;
const LADDER_PEEK_REACH: f32 = 20.0;

static ANIMS_UNAVAILABLE_WARNED: AtomicBool = AtomicBool::new(false);

fn read_bridge_text(engine: &mut dyn GameEngineBridge, path: &str) -> Option<String> {
    let (handle, len) = engine.fs_open_read(path)?;
    let len = match usize::try_from(len) {
        Ok(len) if len <= MAX_ANIM_FILE_BYTES => len,
        _ => {
            engine.fs_close(handle);
            tracing::warn!(
                path,
                bytes = len,
                "skipping unreadable or oversized animation file"
            );
            return None;
        }
    };
    let bytes = engine.fs_read(handle, len);
    engine.fs_close(handle);
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// `AngleVectors`: `(forward, up)`.
fn angle_vectors(angles: Vec3) -> (Vec3, Vec3) {
    let (sp, cp) = angles.x.to_radians().sin_cos();
    let (sy, cy) = angles.y.to_radians().sin_cos();
    let (sr, cr) = angles.z.to_radians().sin_cos();
    let forward = Vec3::new(cp * cy, cp * sy, -sp);
    let up = Vec3::new(cr * sp * cy + sr * sy, cr * sp * sy - sr * cy, cr * cp);
    (forward, up)
}

/// Predictable events raised by the last `Pmove` (oldest first).
fn new_events(ps: &PmovePlayerState, old_sequence: i32) -> impl Iterator<Item = (i32, i32)> {
    let count = ps
        .event_sequence
        .wrapping_sub(old_sequence)
        .clamp(0, MAX_PS_EVENTS as i32);
    (1..=count).rev().map(move |back| {
        let seq = ps.event_sequence.wrapping_sub(back);
        let slot = (seq as u32 as usize) & (MAX_PS_EVENTS - 1);
        (ps.events[slot], ps.event_parms[slot])
    })
}

/// Mirror the animation fields into the networked playerstate (ET keeps them in `ps`).
fn sync_wire_anim(player: &mut NativePlayer) {
    let state = player.anim.state;
    player.wire_ps.legs_anim = state.legs_anim;
    player.wire_ps.torso_anim = state.torso_anim;
    player.wire_ps.legs_timer = state.legs_timer;
    player.wire_ps.torso_timer = state.torso_timer;
}

/// `BG_PlayerStateToEntityState`: `angles2[YAW] = movementDir` (signed byte), the animation
/// fields and `constantLight = stats[STAT_PS_FLAGS]`. Vehicle crew are posed by the client, and a
/// respawned player whose first command has not run yet sends no animation (client fallback).
pub(super) fn write_player_anim_state(es: &mut EntityState, player: &NativePlayer) {
    let dir = player.wire_ps.movement_dir & 0xff;
    let yaw = if dir > 128 { dir - 256 } else { dir };
    es.angles2.x = 0.0;
    es.angles2.y = yaw as f32;
    es.constant_light = i32::from(player.wire_ps.stats[STAT_PS_FLAGS]);
    let awaiting_first_command = player.health > 0 && player.anim.state.dead;
    if player.seat.is_none() && !awaiting_first_command {
        es.legs_anim = player.anim.legs_anim();
        es.torso_anim = player.anim.torso_anim();
    }
}

/// Player state before a command's `Pmove`, for the edge-triggered animation events.
#[derive(Debug, Clone, Copy)]
pub(super) struct PreMoveAnim {
    event_sequence: i32,
    weap_anim: i32,
    weaponstate: i32,
    on_ground: bool,
    on_ladder: bool,
    vertical_speed: f32,
}

impl PreMoveAnim {
    pub(super) fn capture(ps: &PmovePlayerState) -> Self {
        Self {
            event_sequence: ps.event_sequence,
            weap_anim: ps.weap_anim,
            weaponstate: ps.weaponstate,
            on_ground: ps.ground_entity_num != ENTITYNUM_NONE,
            on_ladder: ps.pm_flags.contains(PmFlags::LADDER),
            vertical_speed: ps.velocity.z,
        }
    }
}

/// Drive a living player's animation from one command's `Pmove`: conditions
/// (`BG_AnimUpdatePlayerStateConditions`), `PM_DropTimers`, landing (`PM_CrashLand`), ladder
/// mount / dismount (`PM_CheckLadderMove`), jump (`PM_PlayJumpAnim`), fall pain, locomotion
/// (`PM_Footsteps`), then the `PM_Weapon` reload / drop / raise / alt-mode / fire events.
pub(super) fn animate_after_pmove<W: PmoveWorld + ?Sized>(
    set: Option<&PlayerAnimSet>,
    player: &mut NativePlayer,
    client_num: i32,
    pre: &PreMoveAnim,
    input: &PmoveInput,
    msec: i32,
    world: &W,
) {
    let Some(set) = set else {
        return;
    };
    if player.health <= 0 {
        return;
    }
    let ps = &player.pm_ps;
    let anim = &mut player.anim;
    if anim.state.dead {
        // Respawned: `ClientSpawn` cleared the playerstate's animation fields.
        anim.reset();
    }

    let flags = ps.eflags;
    let prone = flags.contains(EntityFlags::PRONE);
    let on_ground = ps.ground_entity_num != ENTITYNUM_NONE;
    let on_ladder = ps.pm_flags.contains(PmFlags::LADDER);
    let wd = weapon_entry(ps.weapon);
    let midair = !on_ground && !on_ladder && {
        let (_, up) = angle_vectors(ps.view_angles);
        let end = ps.origin - up * MIDAIR_PROBE;
        world
            .trace(ps.origin, end, ps.mins, ps.maxs, MASK_PLAYERSOLID)
            .fraction
            >= 1.0
    };
    let ladder_peek = !on_ground && on_ladder && {
        let (forward, _) = angle_vectors(ps.view_angles);
        let mut eye = ps.origin;
        eye.z += ps.view_height as f32 + LADDER_PEEK_RAISE;
        let end = eye + forward * LADDER_PEEK_REACH;
        world
            .trace(eye, end, ps.mins, ps.maxs, MASK_PLAYERSOLID)
            .surface_flags
            & SURF_LADDER
            == 0
    };
    let frame = PlayerAnimFrame {
        client_num,
        weapon: ps.weapon,
        zooming: flags.contains(EntityFlags::ZOOMING),
        mounted_mg: flags.intersects(EntityFlags::MG42_ACTIVE | EntityFlags::MOUNTEDTANK),
        heavy_weapon_use: ps.persistant[PERS_HWEAPON_USE] != 0,
        view_pitch: ps.view_angles.x,
        attack_held: input.buttons.contains(Buttons::ATTACK),
        weapon_firing: ps.weaponstate == WeaponState::Firing as i32,
        water_level: ps.water_level,
        on_ground,
        on_ladder,
        ladder_peek,
        midair,
        xy_speed: ps.velocity.truncate().length(),
        vertical_speed: ps.velocity.z,
        forward_move: i32::from(input.forward_move),
        right_move: i32::from(input.right_move),
        walking: input.buttons.contains(Buttons::WALKING),
        prone: prone && input.server_time - ps.ext.prone_time > ps.ext.extend_prone_time,
        ducked: ps.pm_flags.contains(PmFlags::DUCKED),
        backwards: ps.pm_flags.contains(PmFlags::BACKWARDS_RUN),
        radio: flags.contains(EntityFlags::TALK)
            && wd.kind & (WEAPON_TYPE_SET | WEAPON_TYPE_SCOPED) == 0,
    };

    anim.update_conditions(&frame);
    anim.drop_timers(msec);
    if on_ground && !pre.on_ground {
        anim.land(set, pre.vertical_speed);
    }
    if on_ladder && !pre.on_ladder && ps.velocity.z < 0.0 {
        anim.climb(set, true);
    } else if !on_ladder && pre.on_ladder && ps.velocity.z > 0.0 {
        anim.climb(set, false);
    }
    for (event, _) in new_events(ps, pre.event_sequence) {
        match event {
            EV_JUMP => anim.jump(set, &frame),
            EV_FALL_DMG_10 | EV_FALL_DMG_15 | EV_FALL_DMG_25 | EV_FALL_DMG_50 => {
                anim.fall_pain(set);
            }
            _ => {}
        }
    }
    anim.footsteps(set, &frame);

    // `PM_BeginWeaponReload`: throwables have no reload animation.
    let reloading = WeaponState::Reloading as i32;
    if ps.weaponstate == reloading
        && pre.weaponstate != reloading
        && wd.firing_mode & FIRING_MODE_THROWABLE == 0
    {
        anim.reload(set, prone);
    }
    // `PM_BeginWeaponChange` / `PM_FinishWeaponChange`: every `PM_StartWeaponAnim` flips the
    // weapon animation's toggle bit, so a changed `weapAnim` marks the switch step.
    if ps.weap_anim != pre.weap_anim {
        match ps.weap_anim & !ANIM_TOGGLEBIT {
            WEAP_DROP => anim.drop_weapon(set),
            WEAP_RAISE => anim.raise_weapon(set, ps.weapon, prone),
            WEAP_ALTSWITCHFROM => anim.alt_weapon_mode(set, ps.weapon, false, prone),
            WEAP_ALTSWITCHTO => anim.alt_weapon_mode(set, ps.weapon, true, prone),
            _ => {}
        }
    }
    let akimbo = wd.attributes & ATTRIBUT_AKIMBO != 0;
    let automatic = wd.firing_mode & FIRING_MODE_AUTOMATIC != 0;
    for (event, parm) in new_events(ps, pre.event_sequence) {
        match event {
            // Binocular artillery spotting returns before the fire animation.
            EV_FIRE_WEAPON if parm == 1 => {}
            // Akimbo: `EV_FIRE_WEAPON` is the `akimboFire` hand -> `ANIM_ET_FIREWEAPON2`.
            EV_FIRE_WEAPON | EV_FIRE_WEAPONB | EV_FIRE_WEAPON_LASTSHOT => {
                anim.fire(set, prone, akimbo && event == EV_FIRE_WEAPON, automatic);
            }
            // `PM_MountedFire`.
            EV_FIRE_WEAPON_MG42 | EV_FIRE_WEAPON_MOUNTEDMG42 | EV_FIRE_WEAPON_AAGUN => {
                anim.fire(set, false, false, false);
            }
            _ => {}
        }
    }
    sync_wire_anim(player);
}

/// `PM_Footsteps` / `PM_DropTimers` for a dead player: hold the death animation, then the
/// wounded `fallen` loop until limbo.
pub(super) fn animate_dead(
    set: Option<&PlayerAnimSet>,
    player: &mut NativePlayer,
    client_num: i32,
    msec: i32,
) {
    let Some(set) = set else {
        return;
    };
    let limbo = player.pm_ps.pm_flags.contains(PmFlags::LIMBO);
    player.anim.dead_frame(set, msec, limbo, client_num);
    sync_wire_anim(player);
}

/// `player_die`: `ANIM_ET_DEATH` with the killer noted by
/// [`NativeVehicleGameHost::note_death_anim_context`].
pub(super) fn animate_death(set: Option<&PlayerAnimSet>, player: &mut NativePlayer) {
    let Some(set) = set else {
        player.anim.killer = None;
        return;
    };
    player.anim.death(set);
    sync_wire_anim(player);
}

impl NativeVehicleGameHost {
    /// Load the player animation group and script once through the game VFS (qagame's
    /// `G_RegisterPlayerClasses` -> `BG_RegisterCharacter` / `BG_AnimParseAnimScript`). A missing
    /// or broken script is logged once and leaves the animation fields at 0.
    pub(super) fn load_player_anims(&mut self, engine: &mut dyn GameEngineBridge) {
        if self.player_anims.is_some() {
            return;
        }
        match PlayerAnimSet::load_with(|path: &str| read_bridge_text(&mut *engine, path)) {
            Ok(set) => {
                tracing::info!(
                    animations = set.animations.len(),
                    "loaded player animation script"
                );
                self.player_anims = Some(Arc::new(set));
            }
            Err(error) => {
                if !ANIMS_UNAVAILABLE_WARNED.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        %error,
                        "player animation script unavailable; players are sent without \
                         legs/torso animation and clients animate them locally"
                    );
                }
            }
        }
    }

    /// Remember who killed `victim` for its death animation (`player_die`:
    /// `ANIM_COND_ENEMY_WEAPON` and `ANIM_COND_ENEMY_POSITION` from `infront(self, inflictor)`).
    /// `from` is the damage source point (`None` for world damage).
    pub(in crate::vehicles) fn note_death_anim_context(
        &mut self,
        victim: i32,
        enemy_weapon: i32,
        from: Option<Vec3>,
    ) {
        let Some(p) = self.players.get_mut(&victim) else {
            return;
        };
        let in_front = from
            .map(|f| f - p.wire_ps.origin)
            .filter(|d| d.is_finite())
            .map(|d| {
                let (forward, _) = angle_vectors(p.wire_ps.viewangles);
                d.normalize_or_zero().dot(forward) > 0.0
            });
        p.anim.note_killer(enemy_weapon, in_front);
    }

    /// `ReviveEntity`: `ANIM_ET_REVIVE` on the freshly respawned playerstate.
    pub(in crate::vehicles) fn animate_revive(&mut self, client: i32) {
        let Some(set) = self.player_anims.clone() else {
            return;
        };
        if let Some(p) = self.players.get_mut(&client)
            && p.health > 0
        {
            p.anim.revive(&set);
            sync_wire_anim(p);
        }
    }
}

//! Server-side ordnance for the Native host: explosive projectiles, placed charges,
//! medic / field ops packs, delayed fire-support strikes, and transient event entities.

mod airstrike;
mod missile;
mod packs;
mod projectiles;
mod state;

#[cfg(test)]
pub(in crate::vehicles) use airstrike::ET_AIRSTRIKE_PLANE;
pub(in crate::vehicles) use airstrike::{
    AIRSTRIKE_BOMB, ARTILLERY_SHELL, ARTILLERY_SPOTTER_SHELL, AirstrikePlane, EV_AIRSTRIKEMESSAGE,
    EV_ARTYMESSAGE, EV_GENERAL_SOUND, EV_MISSILE_FALLING, GAMESOUND_WPN_AIRSTRIKE_PLANE,
    MAX_PENDING_STRIKES, PendingStrike, StrikeKind, WP_ARTY, drop_point, open_sky_above,
    sky_altitude_above,
};
#[cfg(test)]
pub(in crate::vehicles) use missile::RIFLE_GRENADE_ARM_MS;
pub(in crate::vehicles) use missile::{impact_damage, step_missile};
pub(in crate::vehicles) use packs::{
    DroppedPack, DroppedWeapon, EV_ITEM_PICKUP, EV_PLAYER_REVIVE, ITEM_MAXS, ITEM_MINS,
    MAX_PACKS_PER_CLIENT, PackKind, WEAPON_DROP_LIFETIME_MS, weapon_item_index,
};
#[cfg(test)]
pub(in crate::vehicles) use packs::{ET_ITEM, ITEM_HEALTH};
pub(in crate::vehicles) use projectiles::{
    ARMORED_HULL_EXPLOSIVE_SCALE, BounceProfile, EV_GRENADE_BOUNCE, EV_MISSILE_MISS,
    EV_MISSILE_MISS_LARGE, EV_MISSILE_MISS_SMALL, EV_OBITUARY, GRENADE_MAXS, GRENADE_MINS, Launch,
    LiveOrdnance, MASK_MISSILESHOT, MAX_LANDMINES_PER_TEAM, MAX_ORDNANCE_PER_CLIENT, Motion,
    OrdnanceKind, OrdnanceSpec, PW_INVULNERABLE, Path, ProjectileHitBody, TANK_SHELL_SPEED,
    dir_to_byte, launch, means_of_death, ordnance_spec, step_body, support_entity,
};
#[cfg(test)]
pub(in crate::vehicles) use projectiles::{ET_MISSILE, MISSILE_PRESTEP_TIME_MS};
#[cfg(test)]
pub(in crate::vehicles) use state::{
    ET_EVENTS, ORDNANCE_ENTITY_MIN, SLOT_REUSE_DELAY_MS, TEMP_EVENT_LIFETIME_MS,
};
pub(in crate::vehicles) use state::{OrdnanceState, temp_event_state};

#[cfg(test)]
mod tests {
    use etgold_net::TrajectoryType;
    use etgold_physics::bg_classes::{
        WP_BAZOOKA, WP_DYNAMITE, WP_GPG40, WP_GRENADE_LAUNCHER, WP_GRENADE_PINEAPPLE, WP_LANDMINE,
        WP_M7, WP_MORTAR_SET, WP_MORTAR2_SET, WP_PANZERFAUST, WP_SATCHEL, WP_SMOKE_BOMB,
        WP_SMOKE_MARKER,
    };
    use glam::Vec3;

    use super::state::EntityPool;
    use super::*;

    #[test]
    fn trajectories_match_bg_evaluate_trajectory() {
        let p = Path::gravity(
            Vec3::new(0.0, 0.0, 100.0),
            Vec3::new(100.0, 0.0, 400.0),
            1_000,
        );
        assert_eq!(p.position(1_000), Vec3::new(0.0, 0.0, 100.0));
        let at = p.position(1_500);
        assert!((at.x - 50.0).abs() < 1e-3);
        // 100 + 400 * 0.5 - 0.5 * 800 * 0.25 = 200.
        assert!((at.z - 200.0).abs() < 1e-3);
        assert!((p.velocity(1_500).z - 0.0).abs() < 1e-3);
        let l = Path::linear(Vec3::ZERO, Vec3::new(2500.0, 0.0, 0.0), 0);
        assert!(l.position(100).distance(Vec3::new(250.0, 0.0, 0.0)) < 1e-3);
        assert_eq!(Path::stationary(Vec3::ONE, 5).position(999), Vec3::ONE);
        let wire = p.to_wire();
        assert_eq!(wire.tr_type_raw, TrajectoryType::Gravity.as_i32());
        assert_eq!(wire.tr_time, 1_000);
    }

    #[test]
    fn specs_cover_explosives_and_not_bullets_or_tools() {
        for w in [
            WP_GRENADE_LAUNCHER,
            WP_GRENADE_PINEAPPLE,
            WP_PANZERFAUST,
            WP_BAZOOKA,
            WP_GPG40,
            WP_M7,
            WP_MORTAR_SET,
            WP_MORTAR2_SET,
            WP_DYNAMITE,
            WP_SATCHEL,
            WP_LANDMINE,
            WP_SMOKE_MARKER,
            WP_SMOKE_BOMB,
        ] {
            let s = ordnance_spec(w).expect("explosive");
            assert_eq!(s.weapon, w);
        }
        assert_eq!(
            ordnance_spec(WP_PANZERFAUST).map(|s| (s.splash_damage, s.kind)),
            Some((400, OrdnanceKind::Rocket))
        );
        for w in [0, 1, 3, 8, 11, 12, 19, 20, 21, 55, -4, 9999] {
            assert!(ordnance_spec(w).is_none(), "{w}");
        }
        // `EF_BOUNCE | EF_BOUNCE_HALF` ordnance bounces (`G_BounceMissile`), the rest explodes.
        assert!(OrdnanceKind::Grenade.bounces());
        assert!(OrdnanceKind::RifleGrenade.bounces());
        assert!(!OrdnanceKind::Rocket.bounces());
        assert!(!OrdnanceKind::MortarShell.bounces());
        assert_eq!(
            ordnance_spec(WP_SMOKE_MARKER).map(|s| (s.splash_damage, s.splash_radius)),
            Some((140, 140.0)),
            "airstrike canister goes off with 140 / 140"
        );
    }

    #[test]
    fn dir_bytes_and_pool_reuse_delay() {
        assert_eq!(dir_to_byte(Vec3::Z), 5);
        assert_eq!(dir_to_byte(Vec3::NEG_Z), 84);
        assert_eq!(dir_to_byte(Vec3::X), 52);
        assert_eq!(dir_to_byte(Vec3::NEG_X), 143);
        assert_eq!(dir_to_byte(Vec3::Y), 32);
        assert_eq!(dir_to_byte(Vec3::NEG_Y), 104);
        // Sloped terrain normal encodes to a non-axial entry rather than snapping flat up (+Z = 5).
        let slope_byte = dir_to_byte(Vec3::new(0.5, 0.0, 0.866).normalize());
        assert_ne!(slope_byte, 5);
        assert_eq!(dir_to_byte(Vec3::splat(f32::NAN)), 5);

        let mut pool = EntityPool::new(1000, 1003);
        let a = pool.alloc(0).expect("a");
        let b = pool.alloc(0).expect("b");
        let c = pool.alloc(0).expect("c");
        assert_eq!((a, b, c), (1000, 1001, 1002));
        assert_eq!(pool.alloc(0), None, "exhausted");
        pool.free(b, 100);
        pool.free(b, 100);
        pool.free(5, 100);
        assert_eq!(pool.alloc(500), None, "reuse delay");
        assert_eq!(pool.alloc(100 + SLOT_REUSE_DELAY_MS), Some(1001));
        assert_eq!(pool.in_use(), 3);
        assert_eq!(EntityPool::new(10, 5).alloc(0), None);

        let state = OrdnanceState::new(512, 4);
        assert_eq!(state.pool.base, ORDNANCE_ENTITY_MIN);
        let crowded = OrdnanceState::new(512, 300);
        assert_eq!(crowded.pool.base, 812);
        let full = OrdnanceState::new(512, 600);
        assert!(full.pool.freed_at.is_empty());
    }
}

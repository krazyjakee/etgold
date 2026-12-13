//! W:ET / ET:Legacy weapon specifications and context-aware combat weapon selection.

use etgold_physics::WP_DUMMY_MG42;
use etgold_physics::bg_classes::{
    WP_AKIMBO_COLT, WP_AKIMBO_LUGER, WP_AKIMBO_SILENCEDCOLT, WP_AKIMBO_SILENCEDLUGER, WP_BAZOOKA,
    WP_BINOCULARS, WP_CARBINE, WP_COLT, WP_FG42, WP_FG42_SCOPE, WP_FLAMETHROWER, WP_GARAND,
    WP_GARAND_SCOPE, WP_GPG40, WP_GRENADE_LAUNCHER, WP_GRENADE_PINEAPPLE, WP_K43, WP_K43_SCOPE,
    WP_KAR98, WP_KNIFE, WP_KNIFE_KABAR, WP_LUGER, WP_M7, WP_MOBILE_BROWNING,
    WP_MOBILE_BROWNING_SET, WP_MOBILE_MG42, WP_MOBILE_MG42_SET, WP_MORTAR, WP_MORTAR_SET,
    WP_MORTAR2, WP_MORTAR2_SET, WP_MP34, WP_MP40, WP_PANZERFAUST, WP_SILENCED_COLT, WP_SILENCER,
    WP_SMOKE_MARKER, WP_STEN, WP_THOMPSON,
};

use super::DEFAULT_SPLASH_SAFETY_RADIUS;
use crate::bots::locomotion::weapon_can_fire_underwater;

/// Broad combat category of a W:ET weapon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WeaponCategory {
    Melee,
    Pistol,
    Smg,
    Rifle,
    ScopedRifle,
    HeavyMg,
    Rocket,
    RifleGrenade,
    HandGrenade,
    Flamethrower,
    Mortar,
    Utility,
}

/// Per-weapon combat specification mirroring W:ET / ET:Legacy Axis & Allies counterparts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeaponCombatSpec {
    pub weapon_id: u8,
    pub category: WeaponCategory,
    pub min_range: f32,
    pub ideal_range: f32,
    pub max_range: f32,
    /// Projectile speed in Quake units/sec (`0.0` = instant hitscan).
    pub projectile_speed: f32,
    /// Gravity multiplier (`0.0` = flat trajectory, `1.0` = standard `800 u/s^2` arc).
    pub gravity_scale: f32,
    /// Self-splash exclusion radius (Quake units; `0.0` for non-explosive weapons).
    pub splash_radius: f32,
    /// `true` for weapons that build heat (`Sten`, `MP34`, `Mobile MG42`/`Browning`, fixed MG42).
    pub overheats: bool,
    /// `true` when currently in zoomed scoped mode (`WP_*_SCOPE`).
    pub is_scoped: bool,
    /// Corresponding scoped alt weapon ID (e.g. `WP_GARAND -> Some(WP_GARAND_SCOPE)`).
    pub scoped_alt: Option<u8>,
    /// `true` for cooked grenades (`FireOnRelease`: hold attack then release to throw).
    pub fire_on_release: bool,
    /// `true` for Engineer rifle grenades (`WP_GPG40`, `WP_M7`) that consume Engineer charge bar.
    pub uses_engineer_charge: bool,
}

/// Look up the [`WeaponCombatSpec`] for W:ET / ET:Legacy weapon ID `weapon_id`.
#[must_use]
pub const fn weapon_combat_spec(weapon_id: u8) -> WeaponCombatSpec {
    let id = weapon_id as i32;
    let base = WeaponCombatSpec {
        weapon_id,
        category: WeaponCategory::Utility,
        min_range: 0.0,
        ideal_range: 256.0,
        max_range: 512.0,
        projectile_speed: 0.0,
        gravity_scale: 0.0,
        splash_radius: 0.0,
        overheats: false,
        is_scoped: false,
        scoped_alt: None,
        fire_on_release: false,
        uses_engineer_charge: false,
    };
    match id {
        WP_KNIFE | WP_KNIFE_KABAR => WeaponCombatSpec {
            category: WeaponCategory::Melee,
            ideal_range: 48.0,
            max_range: 84.0,
            ..base
        },
        WP_LUGER | WP_COLT | WP_SILENCER | WP_SILENCED_COLT => WeaponCombatSpec {
            category: WeaponCategory::Pistol,
            ideal_range: 360.0,
            max_range: 1_100.0,
            ..base
        },
        WP_AKIMBO_LUGER | WP_AKIMBO_COLT | WP_AKIMBO_SILENCEDLUGER | WP_AKIMBO_SILENCEDCOLT => {
            WeaponCombatSpec {
                category: WeaponCategory::Pistol,
                ideal_range: 320.0,
                max_range: 1_000.0,
                ..base
            }
        }
        WP_MP40 | WP_THOMPSON => WeaponCombatSpec {
            category: WeaponCategory::Smg,
            ideal_range: 520.0,
            max_range: 1_650.0,
            ..base
        },
        WP_STEN | WP_MP34 => WeaponCombatSpec {
            category: WeaponCategory::Smg,
            ideal_range: 620.0,
            max_range: 1_900.0,
            overheats: true,
            ..base
        },
        WP_KAR98 | WP_CARBINE => WeaponCombatSpec {
            category: WeaponCategory::Rifle,
            ideal_range: 850.0,
            max_range: 2_600.0,
            ..base
        },
        WP_GARAND => WeaponCombatSpec {
            category: WeaponCategory::Rifle,
            ideal_range: 1_000.0,
            max_range: 2_800.0,
            scoped_alt: Some(WP_GARAND_SCOPE as u8),
            ..base
        },
        WP_K43 => WeaponCombatSpec {
            category: WeaponCategory::Rifle,
            ideal_range: 1_000.0,
            max_range: 2_800.0,
            scoped_alt: Some(WP_K43_SCOPE as u8),
            ..base
        },
        WP_FG42 => WeaponCombatSpec {
            category: WeaponCategory::Rifle,
            ideal_range: 700.0,
            max_range: 2_100.0,
            scoped_alt: Some(WP_FG42_SCOPE as u8),
            ..base
        },
        WP_GARAND_SCOPE | WP_K43_SCOPE | WP_FG42_SCOPE => WeaponCombatSpec {
            category: WeaponCategory::ScopedRifle,
            min_range: 550.0,
            ideal_range: 2_200.0,
            max_range: 5_000.0,
            is_scoped: true,
            ..base
        },
        WP_PANZERFAUST | WP_BAZOOKA => WeaponCombatSpec {
            category: WeaponCategory::Rocket,
            min_range: DEFAULT_SPLASH_SAFETY_RADIUS,
            ideal_range: 900.0,
            max_range: 3_200.0,
            projectile_speed: 2_500.0,
            splash_radius: DEFAULT_SPLASH_SAFETY_RADIUS,
            ..base
        },
        WP_GPG40 | WP_M7 => WeaponCombatSpec {
            category: WeaponCategory::RifleGrenade,
            min_range: DEFAULT_SPLASH_SAFETY_RADIUS,
            ideal_range: 850.0,
            max_range: 1_900.0,
            projectile_speed: 1_200.0,
            gravity_scale: 1.0,
            splash_radius: DEFAULT_SPLASH_SAFETY_RADIUS,
            uses_engineer_charge: true,
            ..base
        },
        WP_GRENADE_LAUNCHER | WP_GRENADE_PINEAPPLE => WeaponCombatSpec {
            category: WeaponCategory::HandGrenade,
            min_range: DEFAULT_SPLASH_SAFETY_RADIUS,
            ideal_range: 520.0,
            max_range: 920.0,
            projectile_speed: 780.0,
            gravity_scale: 1.0,
            splash_radius: DEFAULT_SPLASH_SAFETY_RADIUS,
            fire_on_release: true,
            ..base
        },
        WP_FLAMETHROWER => WeaponCombatSpec {
            category: WeaponCategory::Flamethrower,
            ideal_range: 260.0,
            max_range: 480.0,
            projectile_speed: 950.0,
            ..base
        },
        WP_MOBILE_MG42
        | WP_MOBILE_MG42_SET
        | WP_MOBILE_BROWNING
        | WP_MOBILE_BROWNING_SET
        | WP_DUMMY_MG42 => WeaponCombatSpec {
            category: WeaponCategory::HeavyMg,
            ideal_range: 1_100.0,
            max_range: 3_200.0,
            overheats: true,
            ..base
        },
        WP_MORTAR | WP_MORTAR_SET | WP_MORTAR2 | WP_MORTAR2_SET => WeaponCombatSpec {
            category: WeaponCategory::Mortar,
            min_range: 512.0,
            ideal_range: 2_400.0,
            max_range: 5_600.0,
            projectile_speed: 2_000.0,
            gravity_scale: 1.0,
            splash_radius: 320.0,
            ..base
        },
        WP_SMOKE_MARKER => WeaponCombatSpec {
            category: WeaponCategory::Utility,
            ideal_range: 520.0,
            max_range: 920.0,
            projectile_speed: 780.0,
            gravity_scale: 1.0,
            ..base
        },
        WP_BINOCULARS => WeaponCombatSpec {
            category: WeaponCategory::Utility,
            ideal_range: 1_800.0,
            max_range: 5_000.0,
            ..base
        },
        _ => base,
    }
}

/// Inventory entry for one weapon owned by a bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnedWeaponAmmo {
    pub weapon_id: u8,
    pub clip: i32,
    pub reserve: i32,
}

impl OwnedWeaponAmmo {
    #[inline]
    #[must_use]
    pub const fn has_any_ammo(self) -> bool {
        let spec = weapon_combat_spec(self.weapon_id);
        matches!(spec.category, WeaponCategory::Melee) || self.clip > 0 || self.reserve > 0
    }
}

/// Weapon selection context passed to [`select_best_weapon`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeaponSelectContext {
    pub target_distance: f32,
    pub target_is_vehicle: bool,
    pub target_is_shielded: bool,
    pub water_level: i32,
    pub current_weapon: u8,
    pub in_mid_duel: bool,
    /// Suppress `WP_GPG40`/`WP_M7` rifle grenades to conserve Engineer charge for dynamite/mines.
    pub disable_rifle_nade: bool,
    pub is_deployed_heavy: bool,
}

/// Select the highest-desirability owned weapon for the current combat context.
///
/// Honors waterproof checks underwater, self-splash distance (`DEFAULT_SPLASH_SAFETY_RADIUS`),
/// `PW_INVULNERABLE` spawn-shield explosive conservation, Engineer charge conservation, and
/// mid-duel empty-clip sidearm/knife switches.
#[must_use]
pub fn select_best_weapon(inventory: &[OwnedWeaponAmmo], ctx: &WeaponSelectContext) -> Option<u8> {
    let mut best: Option<(f32, u8)> = None;
    let dist = ctx.target_distance.max(0.0);

    for &item in inventory {
        if !item.has_any_ammo() {
            continue;
        }
        let spec = weapon_combat_spec(item.weapon_id);
        if spec.category == WeaponCategory::Utility {
            continue;
        }
        if ctx.water_level >= 3 && !weapon_can_fire_underwater(item.weapon_id) {
            continue;
        }
        if ctx.disable_rifle_nade && spec.uses_engineer_charge {
            continue;
        }
        if spec.splash_radius > 0.0 && dist < spec.splash_radius {
            continue;
        }
        if ctx.target_is_shielded
            && matches!(
                spec.category,
                WeaponCategory::Rocket
                    | WeaponCategory::RifleGrenade
                    | WeaponCategory::HandGrenade
                    | WeaponCategory::Mortar
            )
        {
            continue;
        }
        if spec.category == WeaponCategory::Flamethrower
            && (ctx.water_level >= 2 || dist > spec.max_range)
        {
            continue;
        }

        let mut score = match spec.category {
            WeaponCategory::Smg => 0.85,
            WeaponCategory::Rifle => 0.82,
            WeaponCategory::ScopedRifle => {
                if dist >= spec.min_range {
                    0.92
                } else {
                    0.20
                }
            }
            WeaponCategory::HeavyMg => {
                if ctx.is_deployed_heavy {
                    1.05
                } else {
                    0.55
                }
            }
            WeaponCategory::Pistol => 0.52,
            WeaponCategory::Melee => {
                if dist <= spec.max_range {
                    0.65
                } else {
                    0.05
                }
            }
            WeaponCategory::Rocket => {
                if ctx.target_is_vehicle {
                    1.40
                } else if dist >= spec.min_range && dist <= 1_800.0 {
                    0.95
                } else {
                    0.30
                }
            }
            WeaponCategory::RifleGrenade => {
                if dist >= spec.min_range && dist <= spec.max_range {
                    0.88
                } else {
                    0.15
                }
            }
            WeaponCategory::HandGrenade => {
                if dist >= spec.min_range && dist <= spec.max_range {
                    0.45
                } else {
                    0.05
                }
            }
            WeaponCategory::Flamethrower => 0.98,
            WeaponCategory::Mortar => {
                if ctx.is_deployed_heavy && dist >= spec.min_range {
                    1.15
                } else {
                    0.10
                }
            }
            WeaponCategory::Utility => 0.0,
        };

        if dist > spec.max_range {
            score *= 0.15;
        } else {
            let range_delta = (dist - spec.ideal_range).abs() / spec.max_range.max(1.0);
            score *= (1.0 - 0.35 * range_delta).clamp(0.4, 1.0);
        }

        // Mid-duel clip-empty fallback: strongly prefer loaded sidearm/knife over empty primary.
        if ctx.in_mid_duel && !matches!(spec.category, WeaponCategory::Melee) && item.clip <= 0 {
            score *= 0.25;
        }

        // Hysteresis to avoid weapon-switch thrashing on ties or while a switch is in flight.
        if item.weapon_id == ctx.current_weapon {
            score += 0.12;
        }

        if best.is_none_or(|(best_score, _)| score > best_score) {
            best = Some((score, item.weapon_id));
        }
    }

    best.map(|(_, w)| w)
}

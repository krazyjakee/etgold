//! Who fired this frame (`EV_FIRE_WEAPON` / `EV_FIRE_WEAPONB`, `cent->akimboFire`), brass
//! ejection sources and world-space muzzle anchors for the muzzle flash VFX.

use std::collections::{HashMap, HashSet};

use crate::bridge::net_loop::LiveFrame;
use crate::render::{et_to_bevy_normal, et_to_bevy_pos};
use bevy::prelude::*;
use etgold_cgame::bg_public::EF_ZOOMING;
use etgold_cgame::{CGameAudioEvent, CGameModule, CGameOutput, ShotHand, VfxKind};

#[inline]
fn vec3_exact_key(v: glam::Vec3) -> [u32; 3] {
    [
        if v.x == 0.0 { 0 } else { v.x.to_bits() },
        if v.y == 0.0 { 0 } else { v.y.to_bits() },
        if v.z == 0.0 { 0 } else { v.z.to_bits() },
    ]
}

/// Entity that fired a weapon whose `MuzzleFlash` / `FlameStream` VFX is at `origin`: the
/// `EV_FIRE_WEAPON` sound is emitted with the same origin and its `entity_num`.
#[must_use]
pub fn muzzle_flash_shooter(out: &CGameOutput, origin: glam::Vec3) -> Option<i32> {
    out.audio.iter().find_map(|a| match a {
        CGameAudioEvent::Spatial {
            origin: o,
            entity_num: Some(n),
            ..
        } if *o == origin => Some(*n),
        _ => None,
    })
}

/// Returns `true` if `entity_num` fired a weapon this frame without allocating a `HashSet`.
///
/// Prefers the explicit per-shot presentation records in [`CGameOutput::shots`], falling
/// back to spatial audio origin matching only when a synthetic test output omits `shots`.
#[must_use]
pub fn entity_fired_this_frame(out: &CGameOutput, entity_num: i32) -> bool {
    if !out.shots.is_empty() {
        return out
            .shots
            .iter()
            .any(|s| s.shooter_entity_num == entity_num && s.e_flags & EF_ZOOMING == 0);
    }
    // Legacy fallback when synthetic test output populates only `audio` + `vfx`.
    let has_own_sound = out.audio.iter().any(|a| {
        matches!(
            a,
            CGameAudioEvent::Spatial {
                entity_num: Some(n),
                ..
            } if *n == entity_num
        )
    });
    has_own_sound
        && out
            .vfx
            .iter()
            .filter(|v| matches!(v.kind, VfxKind::MuzzleFlash | VfxKind::FlameStream))
            .any(|v| muzzle_flash_shooter(out, v.origin) == Some(entity_num))
}

/// Populates `shooters` with every entity that fired this frame in $O(S)$ time from
/// [`CGameOutput::shots`], or $O(V + A)$ from legacy audio/VFX records when `shots` is
/// empty.
pub(super) fn collect_frame_shooters_into(
    out: &CGameOutput,
    shooters: &mut HashSet<i32>,
    spatial_origins: &mut HashMap<[u32; 3], i32>,
) {
    shooters.clear();
    if !out.shots.is_empty() {
        for shot in &out.shots {
            if shot.e_flags & EF_ZOOMING == 0 {
                shooters.insert(shot.shooter_entity_num);
            }
        }
        return;
    }
    let has_fire_vfx = out
        .vfx
        .iter()
        .any(|v| matches!(v.kind, VfxKind::MuzzleFlash | VfxKind::FlameStream));
    if !has_fire_vfx {
        return;
    }
    spatial_origins.clear();
    for a in &out.audio {
        if let CGameAudioEvent::Spatial {
            origin,
            entity_num: Some(n),
            ..
        } = a
        {
            spatial_origins.entry(vec3_exact_key(*origin)).or_insert(*n);
        }
    }
    for v in &out.vfx {
        if matches!(v.kind, VfxKind::MuzzleFlash | VfxKind::FlameStream)
            && let Some(&n) = spatial_origins.get(&vec3_exact_key(v.origin))
        {
            shooters.insert(n);
        }
    }
}

/// `cent->akimboFire` from a raw `entity_event_t` value: `Some(true)` for `EV_FIRE_WEAPONB`,
/// `Some(false)` for `EV_FIRE_WEAPON` (`CG_EntityEvent`), `None` for any other event.
#[must_use]
pub(super) fn akimbo_fire_from_event(raw_event: i32) -> Option<bool> {
    use etgold_cgame::events::{EV_EVENT_MASK, EntityEvent};
    match EntityEvent::from_raw(raw_event & EV_EVENT_MASK) {
        EntityEvent::FireWeapon => Some(false),
        EntityEvent::FireWeaponB => Some(true),
        _ => None,
    }
}

/// The hand of the newest fire event in a playerstate event ring (`ps->events`), newest first.
#[must_use]
pub(super) fn akimbo_fire_from_ps(ps: &etgold_net::PlayerState) -> Option<bool> {
    let n = ps.events.len() as i32;
    (1..=n).find_map(|back| {
        let slot = (ps.event_sequence - back).rem_euclid(n) as usize;
        akimbo_fire_from_event(ps.events[slot])
    })
}

/// `ejectBrassFunc` of a `.weap` (`CG_MachineGunEjectBrass` / `CG_PanzerFaustEjectBrass`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EjectBrassFunc {
    MachineGun,
    PanzerFaust,
}

impl EjectBrassFunc {
    /// `CG_RW_ParseClient` `ejectBrassFunc` names (case-insensitive); anything else ejects
    /// nothing.
    #[must_use]
    pub fn parse(name: Option<&str>) -> Option<Self> {
        let name = name?;
        if name.eq_ignore_ascii_case("MachineGunEjectBrass") {
            Some(Self::MachineGun)
        } else if name.eq_ignore_ascii_case("PanzerFaustEjectBrass") {
            Some(Self::PanzerFaust)
        } else {
            None
        }
    }
}

/// A third-person shooter's brass ejection data (`weaponInfo_t` of its held weapon).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThirdPersonBrass {
    pub func: EjectBrassFunc,
    /// Held weapon (`WEAPON_TYPE_MG | WEAPON_TYPE_RIFLE` throw the long machinegun shell).
    pub weapon: i32,
    /// `thirdPerson.ejectBrassOffset` (forward, left, up).
    pub offset: glam::Vec3,
}

/// The local viewmodel's brass ejection points (`handRefEnt` `tag_brass` / `tag_brass2` plus
/// `firstPerson.ejectBrassOffset` along the view axes), native Z-up.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FirstPersonBrass {
    pub client: i32,
    pub func: EjectBrassFunc,
    pub weapon: i32,
    /// Predicted player `eFlags` (`EF_MOUNTEDTANK`, `EF_MG42_ACTIVE`, `EF_AAGUN_ACTIVE`,
    /// `EF_ZOOMING`).
    pub e_flags: i32,
    /// `[EV_FIRE_WEAPON hand, EV_FIRE_WEAPONB hand]`: `tag_brass2` / `tag_brass` on akimbos,
    /// `tag_brass` twice otherwise.
    pub points: [glam::Vec3; 2],
    /// View axes (`AnglesToAxis(lerpAngles)`: forward, left, up).
    pub axis: glam::Mat3,
    /// Player velocity (`pos.trDelta`).
    pub velocity: glam::Vec3,
    /// Player origin (`lerpOrigin`) and `thirdPerson.ejectBrassOffset` (the panzerfaust tube
    /// leaves from the body even in first person).
    pub origin: glam::Vec3,
    pub third_person_offset: glam::Vec3,
}

/// World-space (Bevy) muzzle positions / directions from `tag_flash`, for muzzle flash VFX.
#[derive(Resource, Debug, Default, Clone)]
pub struct MuzzleAnchors {
    /// Third-person weapons by entity number (refreshed after transform propagation): the
    /// right hand (`tag_weapon`), or the only gun.
    pub entities: HashMap<i32, (Vec3, Vec3)>,
    /// Third-person left-hand (`tag_weapon2`) akimbo pistols.
    pub entities_b: HashMap<i32, (Vec3, Vec3)>,
    /// First-person viewmodel muzzle of the local client (`(client, pos, dir)`): the
    /// `EV_FIRE_WEAPON` hand (`tag_flash2` on akimbos).
    pub first_person: Option<(i32, Vec3, Vec3)>,
    /// First-person `EV_FIRE_WEAPONB` hand of an akimbo viewmodel (`tag_flash`).
    pub first_person_b: Option<(Vec3, Vec3)>,
    /// `cent->akimboFire` by entity number: the latest fire event was `EV_FIRE_WEAPONB`.
    pub akimbo_fire: HashMap<i32, bool>,
    /// Third-person brass sources by entity number.
    pub third_person_brass: HashMap<i32, ThirdPersonBrass>,
    /// World-space (Bevy) origin of the tank-top gun (`tank->mountedMG42.origin`) by gunner
    /// entity number, where third-person tank MG brass leaves (`CG_MachineGunEjectBrass`).
    pub mounted_guns: HashMap<i32, Vec3>,
    /// The local viewmodel's brass ejection.
    pub first_person_brass: Option<FirstPersonBrass>,
    /// Entities that fired this frame, populated once per frame by [`record_fire_hands_system`]
    /// so [`update_held_weapons_system`] and `sync_viewmodel_system` avoid rescanning
    /// `LiveFrame::output` audio/VFX lists.
    pub frame_shooters: HashSet<i32>,
    /// `true` once [`record_fire_hands_system`] has populated [`Self::frame_shooters`] for the
    /// active frame (`false` in isolated unit tests that skip [`record_fire_hands_system`]).
    pub frame_shooters_recorded: bool,
}

impl MuzzleAnchors {
    /// `cent->akimboFire` of `entity_num`.
    #[must_use]
    pub fn akimbo_fire(&self, entity_num: i32) -> bool {
        self.akimbo_fire.get(&entity_num).copied().unwrap_or(false)
    }

    /// Muzzle of `entity_num` for an explicit firing hand (`left_hand = true` selects the
    /// akimbo `EV_FIRE_WEAPONB` hand).
    #[must_use]
    pub fn anchor_for_hand(&self, entity_num: i32, left_hand: bool) -> Option<(Vec3, Vec3)> {
        match self.first_person {
            Some((client, pos, dir)) if client == entity_num => Some(
                self.first_person_b
                    .filter(|_| left_hand)
                    .unwrap_or((pos, dir)),
            ),
            _ => left_hand
                .then(|| self.entities_b.get(&entity_num))
                .flatten()
                .or_else(|| self.entities.get(&entity_num))
                .copied(),
        }
    }

    /// Muzzle of `entity_num`, preferring the first-person viewmodel; akimbos use the hand of
    /// the latest fire event (`CG_AddPlayerWeapon` flash placement).
    #[must_use]
    pub fn anchor(&self, entity_num: i32) -> Option<(Vec3, Vec3)> {
        self.anchor_for_hand(entity_num, self.akimbo_fire(entity_num))
    }
}

/// Marks a third-person `tag_flash` node of entity `entity_num`.
#[derive(Component, Debug, Clone, Copy)]
pub struct MuzzleAnchor {
    /// Server entity number.
    pub entity_num: i32,
    /// `true` on the left-hand (`tag_weapon2`) akimbo pistol.
    pub left_hand: bool,
}

/// Marks the third-person tank-top gun model (`tank->mountedMG42`) manned by `gunner`.
#[derive(Component, Debug, Clone, Copy)]
pub struct MountedGunAnchor {
    /// Server entity number of the gunner.
    pub gunner: i32,
}

/// Empties [`MuzzleAnchors::frame_shooters`], marking it `recorded` (without tripping change
/// detection when already in that state).
fn reset_frame_shooters(anchors: &mut ResMut<MuzzleAnchors>, recorded: bool) {
    if !anchors.frame_shooters.is_empty() || anchors.frame_shooters_recorded != recorded {
        anchors.frame_shooters.clear();
        anchors.frame_shooters_recorded = recorded;
    }
}

/// `PostUpdate`, between the cgame frame and the VFX routing: records `cent->akimboFire` for
/// every entity that fired this frame from its `EV_FIRE_WEAPON` / `EV_FIRE_WEAPONB` event (the
/// predicted playerstate's ring for the local client, the entity state otherwise).
pub fn record_fire_hands_system(
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<crate::bridge::ClientGameSession>>,
    anchors: Option<ResMut<MuzzleAnchors>>,
    mut spatial_origins: Local<HashMap<[u32; 3], i32>>,
) {
    let Some(mut anchors) = anchors else {
        return;
    };
    let (Some(frame), Some(session)) = (frame, session) else {
        reset_frame_shooters(&mut anchors, false);
        return;
    };
    if !frame.active {
        reset_frame_shooters(&mut anchors, false);
        return;
    }
    if !frame.output.shots.is_empty() {
        let MuzzleAnchors {
            frame_shooters,
            frame_shooters_recorded,
            akimbo_fire,
            ..
        } = &mut *anchors;
        frame_shooters.clear();
        *frame_shooters_recorded = true;
        for shot in &frame.output.shots {
            if shot.e_flags & EF_ZOOMING != 0 {
                continue;
            }
            frame_shooters.insert(shot.shooter_entity_num);
            match shot.hand {
                ShotHand::AkimboLeft => {
                    akimbo_fire.insert(shot.shooter_entity_num, true);
                }
                ShotHand::Main if !shot.last_shot => {
                    akimbo_fire.insert(shot.shooter_entity_num, false);
                }
                ShotHand::Main | ShotHand::Mounted => {}
            }
        }
        return;
    }
    let has_fire_vfx = frame
        .output
        .vfx
        .iter()
        .any(|v| matches!(v.kind, VfxKind::MuzzleFlash | VfxKind::FlameStream));
    if !has_fire_vfx {
        reset_frame_shooters(&mut anchors, true);
        return;
    }
    let MuzzleAnchors {
        frame_shooters,
        frame_shooters_recorded,
        akimbo_fire,
        ..
    } = &mut *anchors;
    collect_frame_shooters_into(&frame.output, frame_shooters, &mut spatial_origins);
    *frame_shooters_recorded = true;
    if frame_shooters.is_empty() {
        return;
    }
    let ps = session.cgame.prediction.predicted_player_state();
    let entities = session.cgame.interpolated_entities();
    for &n in frame_shooters.iter() {
        let hand = if n == ps.client_num {
            akimbo_fire_from_ps(ps)
        } else {
            entities
                .iter()
                .find(|e| e.number == n)
                .and_then(|e| akimbo_fire_from_event(e.state.event))
        };
        // `EV_FIRE_WEAPON_LASTSHOT` / mounted guns leave `akimboFire` as it was.
        if let Some(hand) = hand {
            akimbo_fire.insert(n, hand);
        }
    }
}

/// `PostUpdate` (after transform propagation): records every third-person `tag_flash` position
/// into [`MuzzleAnchors`].
pub fn record_muzzle_anchors_system(
    mut anchors: ResMut<MuzzleAnchors>,
    nodes: Query<(&MuzzleAnchor, &GlobalTransform)>,
    guns: Query<(&MountedGunAnchor, &GlobalTransform)>,
) {
    anchors.entities.clear();
    anchors.entities_b.clear();
    anchors.mounted_guns.clear();
    for (gun, transform) in &guns {
        anchors
            .mounted_guns
            .insert(gun.gunner, transform.translation());
    }
    for (anchor, transform) in &nodes {
        // The node's local +X is the tag's forward axis (ET +X): the normalized first basis
        // column, sign-corrected for mirrored bases exactly like
        // `to_scale_rotation_translation`, without its full rotation extraction.
        let basis = transform.affine().matrix3;
        let forward = (Vec3::from(basis.x_axis) * basis.determinant().signum()).normalize_or_zero();
        let map = if anchor.left_hand {
            &mut anchors.entities_b
        } else {
            &mut anchors.entities
        };
        map.insert(anchor.entity_num, (transform.translation(), forward));
    }
}

/// ET-space point / direction pair converted to Bevy space.
#[must_use]
pub fn et_anchor_to_bevy(origin: glam::Vec3, dir: glam::Vec3) -> (Vec3, Vec3) {
    (et_to_bevy_pos(origin), et_to_bevy_normal(dir))
}

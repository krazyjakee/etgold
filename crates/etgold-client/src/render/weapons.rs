//! Weapon render assets (`CG_RegisterWeapon`): `weapons/<name>.weap` + `weapon.cfg` per weapon,
//! shared `.md3` / `.mdc` / `.skin` caches, third-person held weapons on `tag_weapon`
//! (`CG_AddPlayerWeapon` with `ps == NULL`) and muzzle anchors on `tag_flash` (#109, #110).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use etgold_cgame::weapons::WeaponId;
use etgold_cgame::{CGameAudioEvent, CGameModule, CGameOutput, VfxKind};
use etgold_models::{Md3Model, SkinMapping, WeaponAnimation, WeaponFile, load_weapon_config};
use etgold_vfs::Vfs;
use tracing::debug;

use super::bsp_loader::{LoadedMapAssets, MapVfsResource};
use super::characters::{CharacterAnimState, CharacterRig, EF_DEAD};
use super::material::{ModelMaterialCache, Q3EnhancedMaterial, Q3MaterialAnimations};
use super::models::{
    ModelMaterial, Q3ModelAssetCtx, md3_parts_q3, tag_model_deform_entity, tag_pose_to_bevy,
};
use super::presets::{RenderSettings, VisualPreset};
use super::{TextureCache, et_to_bevy_normal, et_to_bevy_pos};
use crate::bridge::net_loop::LiveFrame;

/// Static meshes + materials of a model at frame 0 ([`Q3EnhancedMaterial`] for scripted and
/// bare-texture surfaces alike, so held weapons get the Classic in-shader grading, #208).
pub type ModelParts = Arc<Vec<(Handle<Mesh>, ModelMaterial)>>;

/// `MUZZLE_FLASH_TIME` (ms).
pub const MUZZLE_FLASH_TIME_MS: i32 = 30;

/// `EF_MG42_ACTIVE`.
pub const EF_MG42_ACTIVE: i32 = 0x0000_0020;
/// `EF_NODRAW`.
pub const EF_NODRAW: i32 = 0x0000_0040;
/// `EF_MOUNTEDTANK` (`EF_TAGCONNECT`).
pub const EF_MOUNTEDTANK: i32 = 0x0000_8000;
/// `EF_ZOOMING` (binoculars up).
pub const EF_ZOOMING: i32 = 0x0004_0000;
/// `EF_PRONE_MOVING`.
pub const EF_PRONE_MOVING: i32 = 0x0010_0000;
/// `EF_AAGUN_ACTIVE`.
pub const EF_AAGUN_ACTIVE: i32 = 0x0040_0000;

/// `bg_weapontable[].weapFile`: the `weapons/<name>.weap` stem for a `weapon_t`.
#[must_use]
pub const fn weap_file_name(weapon: i32) -> Option<&'static str> {
    match WeaponId::from_i32(weapon) {
        Some(id) => etgold_cgame::weapons::weap_file_name(id),
        None => None,
    }
}

/// `.weap` path for a `weapon_t`.
#[must_use]
pub fn weap_file_path(weapon: i32) -> Option<String> {
    weap_file_name(weapon).map(|n| format!("weapons/{n}.weap"))
}

/// Stock `missileModel` for weapons whose `.weap` is missing (pak0 / legacy data).
#[must_use]
pub const fn missile_model_fallback(weapon: i32) -> Option<&'static str> {
    Some(match weapon {
        4 | 17 => "models/ammo/grenade1.md3",
        9 => "models/weapons2/grenade/pineapple.md3",
        5 | 53 => "models/ammo/rocket/rocket.md3",
        15 => "models/multiplayer/dynamite/dynamite.md3",
        22 => "models/multiplayer/smokegrenade/smokegrenade.md3",
        26 => "models/multiplayer/landmine/landmine.md3",
        27 => "models/multiplayer/satchel/satchel_world.md3",
        29 => "models/multiplayer/smokebomb/smokebomb.md3",
        34 | 43 | 51 | 52 => "models/multiplayer/mortar/mortar_shell.md3",
        37 => "models/multiplayer/kar98/v_kar98_scope.md3",
        38 => "models/multiplayer/m1_garand/m1_garand_prj.md3",
        _ => return None,
    })
}

/// `.weap` contents synthesised from the cgame weapon table when the file is missing.
#[must_use]
pub fn fallback_weapon_file(weapon: i32) -> WeaponFile {
    let mut file = WeaponFile::default();
    if let Some(def) = WeaponId::from_i32(weapon).map(WeaponId::def) {
        let non_empty = |s: &str| (!s.is_empty()).then(|| s.to_owned());
        file.first_person.model = non_empty(def.viewmodel_path);
        file.third_person.model = non_empty(def.worldmodel_path);
        file.pickup_model = non_empty(def.worldmodel_path);
    }
    file.missile_model = missile_model_fallback(weapon).map(str::to_owned);
    file
}

/// Parsed per-weapon render data.
#[derive(Debug, Clone, Default)]
pub struct WeaponAssets {
    /// `.weap` contents (or [`fallback_weapon_file`]).
    pub file: WeaponFile,
    /// `weapon.cfg` animations (empty = rest pose).
    pub anims: Vec<WeaponAnimation>,
}

impl WeaponAssets {
    /// Third-person (held) model path.
    #[must_use]
    pub fn third_person_model(&self) -> Option<&str> {
        self.file
            .third_person
            .model
            .as_deref()
            .or(self.file.pickup_model.as_deref())
    }

    /// Dropped-weapon model (`weaponModel[W_PU_MODEL]`, then the held model).
    #[must_use]
    pub fn pickup_model(&self) -> Option<&str> {
        self.file
            .pickup_model
            .as_deref()
            .or(self.file.third_person.model.as_deref())
    }
}

/// Weapon definitions plus shared model / skin / static-mesh caches.
#[derive(Resource, Default)]
pub struct WeaponAssetCache {
    vfs_id: usize,
    /// `(map_ptr, texture_epoch, preset)` that GPU [`Self::parts`] handles were built against
    /// (#372): any change flushes GPU handles while preserving CPU `.weap`/`.md3`/`.skin` caches.
    gpu_state: Option<(usize, u64, VisualPreset)>,
    weapons: HashMap<i32, Arc<WeaponAssets>>,
    models: HashMap<String, Option<Arc<Md3Model>>>,
    skins: HashMap<String, Option<Arc<SkinMapping>>>,
    parts: HashMap<(String, String), Option<ModelParts>>,
}

impl WeaponAssetCache {
    /// Drop everything when the mounted VFS changes.
    pub fn sync_vfs(&mut self, vfs: &Arc<Vfs>) {
        let id = Arc::as_ptr(vfs) as usize;
        if id != self.vfs_id {
            *self = Self {
                vfs_id: id,
                ..Self::default()
            };
        }
    }

    /// Drops cached GPU mesh/material [`Self::parts`] handles whenever the loaded map,
    /// [`TextureCache::epoch`] (`vid_restart`), or [`VisualPreset`] changes, while keeping CPU
    /// weapon/model/skin caches warm on the same VFS (#372).
    pub fn sync_gpu_state(&mut self, map_ptr: usize, texture_epoch: u64, preset: VisualPreset) {
        let key = (map_ptr, texture_epoch, preset);
        if self.gpu_state != Some(key) {
            self.gpu_state = Some(key);
            self.parts.clear();
        }
    }

    /// CPU-only copy (definitions, models, skins; no GPU parts) for a background map load.
    #[must_use]
    pub fn staging_copy(&self) -> Self {
        Self {
            vfs_id: self.vfs_id,
            gpu_state: None,
            weapons: self.weapons.clone(),
            models: self.models.clone(),
            skins: self.skins.clone(),
            parts: HashMap::new(),
        }
    }

    /// Loads the definition, third-person model and skin of every stock weapon not cached yet
    /// (worker side, #211) and returns their surface shaders, so the first held weapon of each
    /// kind does not parse models / decode textures on the main thread mid-combat.
    pub fn prewarm_stock(&mut self, vfs: &Vfs) -> Vec<String> {
        let mut shaders = Vec::new();
        for weapon in 1..64 {
            if weap_file_name(weapon).is_none() {
                continue;
            }
            let assets = self.weapon(vfs, weapon);
            let Some(model_path) = assets.third_person_model().map(str::to_owned) else {
                continue;
            };
            let skin = assets
                .file
                .third_person
                .skin
                .as_deref()
                .and_then(|path| self.skin(vfs, path));
            let Some(model) = self.model(vfs, &model_path) else {
                continue;
            };
            for idx in 0..model.surfaces.len() {
                if let Some(shader) = model.resolve_shader(idx, skin.as_deref()) {
                    shaders.push(shader.to_owned());
                }
            }
        }
        shaders.sort_unstable();
        shaders.dedup();
        shaders
    }

    /// Adopts what a background map load pre-warmed in its [`Self::staging_copy`].
    pub fn absorb_staged(&mut self, staged: Self) {
        if staged.vfs_id != self.vfs_id {
            return;
        }
        for (key, value) in staged.weapons {
            self.weapons.entry(key).or_insert(value);
        }
        for (key, value) in staged.models {
            self.models.entry(key).or_insert(value);
        }
        for (key, value) in staged.skins {
            self.skins.entry(key).or_insert(value);
        }
    }

    /// Weapon definition for `weapon` (loaded once).
    pub fn weapon(&mut self, vfs: &Vfs, weapon: i32) -> Arc<WeaponAssets> {
        if let Some(w) = self.weapons.get(&weapon) {
            return Arc::clone(w);
        }
        let fallback = fallback_weapon_file(weapon);
        let mut file = match weap_file_path(weapon)
            .map(|p| (WeaponFile::load_from_vfs_with_diagnostics(vfs, &p), p))
        {
            Some((Ok(parsed), path)) => {
                for diag in &parsed.diagnostics {
                    debug!(
                        path,
                        line = diag.line,
                        message = %diag.message,
                        "weapon file diagnostic"
                    );
                }
                parsed.file
            }
            Some((Err(err), path)) => {
                debug!(path, %err, "weapon file unavailable, using weapon table models");
                fallback.clone()
            }
            None => fallback.clone(),
        };
        if file.missile_model.is_none() {
            file.missile_model = fallback.missile_model;
        }
        if file.third_person.model.is_none() {
            file.third_person.model = fallback.third_person.model;
        }
        if file.hands_model.is_none() && file.first_person.model.is_none() {
            file.first_person.model = fallback.first_person.model;
        }
        let anims = file
            .weapon_config
            .as_deref()
            .and_then(|cfg| {
                load_weapon_config(vfs, cfg)
                    .map_err(|err| debug!(cfg, %err, "weapon.cfg unavailable"))
                    .ok()
            })
            .unwrap_or_default();
        let assets = Arc::new(WeaponAssets { file, anims });
        self.weapons.insert(weapon, Arc::clone(&assets));
        assets
    }

    /// Vertex model (`.md3`, falling back to `.mdc`), loaded once.
    pub fn model(&mut self, vfs: &Vfs, path: &str) -> Option<Arc<Md3Model>> {
        self.models
            .entry(path.to_ascii_lowercase())
            .or_insert_with(|| {
                Md3Model::load_from_vfs(vfs, path)
                    .map_err(|err| debug!(path, %err, "failed to load weapon model"))
                    .ok()
                    .map(Arc::new)
            })
            .clone()
    }

    /// `.skin` file, loaded once.
    pub fn skin(&mut self, vfs: &Vfs, path: &str) -> Option<Arc<SkinMapping>> {
        self.skins
            .entry(path.to_ascii_lowercase())
            .or_insert_with(|| SkinMapping::load_from_vfs(vfs, path).ok().map(Arc::new))
            .clone()
    }

    /// Frame-0 meshes + materials of `path` with an optional `.skin`, built once.
    pub fn static_parts(
        &mut self,
        path: &str,
        skin: Option<&str>,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) -> Option<ModelParts> {
        let key = (
            path.to_ascii_lowercase(),
            skin.unwrap_or_default().to_ascii_lowercase(),
        );
        if let Some(cached) = self.parts.get(&key) {
            return cached.clone();
        }
        let vfs = ctx.vfs?;
        let model = self.model(vfs, path);
        let skin = skin.and_then(|s| self.skin(vfs, s));
        let parts = model.and_then(|m| {
            let parts = md3_parts_q3(&m, 0, skin.as_deref(), ctx);
            (!parts.is_empty()).then(|| Arc::new(parts))
        });
        self.parts.insert(key, parts.clone());
        parts
    }
}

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
#[must_use]
pub fn entity_fired_this_frame(out: &CGameOutput, entity_num: i32) -> bool {
    // O(A) pre-check (#218): without a spatial sound of its own the entity cannot have fired,
    // which skips the per-flash audio scans on almost every frame.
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

/// Populates `shooters` with every entity that fired this frame in $O(V + A)$ time using reusable
/// scratch collections.
pub fn collect_frame_shooters_into(
    out: &CGameOutput,
    shooters: &mut HashSet<i32>,
    spatial_origins: &mut HashMap<[u32; 3], i32>,
) {
    shooters.clear();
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

/// Every entity that fired this frame.
#[must_use]
pub fn frame_shooters(out: &CGameOutput) -> HashSet<i32> {
    let mut shooters = HashSet::new();
    let mut spatial_origins = HashMap::new();
    collect_frame_shooters_into(out, &mut shooters, &mut spatial_origins);
    shooters
}

/// `cent->akimboFire` from a raw `entity_event_t` value: `Some(true)` for `EV_FIRE_WEAPONB`,
/// `Some(false)` for `EV_FIRE_WEAPON` (`CG_EntityEvent`), `None` for any other event.
#[must_use]
pub fn akimbo_fire_from_event(raw_event: i32) -> Option<bool> {
    use etgold_cgame::events::{EV_EVENT_MASK, EntityEvent};
    match EntityEvent::from_raw(raw_event & EV_EVENT_MASK) {
        EntityEvent::FireWeapon => Some(false),
        EntityEvent::FireWeaponB => Some(true),
        _ => None,
    }
}

/// The hand of the newest fire event in a playerstate event ring (`ps->events`), newest first.
#[must_use]
pub fn akimbo_fire_from_ps(ps: &etgold_net::PlayerState) -> Option<bool> {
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

    /// Muzzle of `entity_num`, preferring the first-person viewmodel; akimbos use the hand of
    /// the latest fire event (`CG_AddPlayerWeapon` flash placement).
    #[must_use]
    pub fn anchor(&self, entity_num: i32) -> Option<(Vec3, Vec3)> {
        let b = self.akimbo_fire(entity_num);
        match self.first_person {
            Some((client, pos, dir)) if client == entity_num => {
                Some(self.first_person_b.filter(|_| b).unwrap_or((pos, dir)))
            }
            _ => b
                .then(|| self.entities_b.get(&entity_num))
                .flatten()
                .or_else(|| self.entities.get(&entity_num))
                .copied(),
        }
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

/// `PostUpdate`, between the cgame frame and the VFX routing: records `cent->akimboFire` for
/// every entity that fired this frame from its `EV_FIRE_WEAPON` / `EV_FIRE_WEAPONB` event (the
/// predicted playerstate's ring for the local client, the entity state otherwise).
pub fn record_fire_hands_system(
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<crate::bridge::ClientGameSession>>,
    anchors: Option<ResMut<MuzzleAnchors>>,
    mut scratch: Local<HeldWeaponScratch>,
) {
    let Some(mut anchors) = anchors else {
        return;
    };
    let (Some(frame), Some(session)) = (frame, session) else {
        if !anchors.frame_shooters.is_empty() || anchors.frame_shooters_recorded {
            anchors.frame_shooters.clear();
            anchors.frame_shooters_recorded = false;
        }
        return;
    };
    if !frame.active {
        if !anchors.frame_shooters.is_empty() || anchors.frame_shooters_recorded {
            anchors.frame_shooters.clear();
            anchors.frame_shooters_recorded = false;
        }
        return;
    }
    let has_fire_vfx = frame
        .output
        .vfx
        .iter()
        .any(|v| matches!(v.kind, VfxKind::MuzzleFlash | VfxKind::FlameStream));
    if !has_fire_vfx {
        if !anchors.frame_shooters.is_empty() || !anchors.frame_shooters_recorded {
            anchors.frame_shooters.clear();
            anchors.frame_shooters_recorded = true;
        }
        return;
    }
    let scratch = &mut *scratch;
    let MuzzleAnchors {
        frame_shooters,
        frame_shooters_recorded,
        akimbo_fire,
        ..
    } = &mut *anchors;
    collect_frame_shooters_into(&frame.output, frame_shooters, &mut scratch.spatial_origins);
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

/// Third-person held weapon state on a character root.
#[derive(Component, Debug, Clone, Default)]
pub struct HeldWeapon {
    weapon: i32,
    /// Uniform team the skins were chosen for.
    team: i32,
    holders: Vec<Entity>,
    /// Flash nodes and whether each rides the left-hand (`tag_weapon2`) akimbo pistol.
    flashes: Vec<(Entity, bool)>,
    /// Both hands hold a gun (akimbo pistols): only the firing hand flashes.
    akimbo: bool,
    /// `.weap` brass ejection of the held weapon.
    brass: Option<ThirdPersonBrass>,
    fired_ms: Option<i32>,
}

/// Whether a third-person weapon is hidden (`CG_AddPlayerWeapon` early returns): binoculars
/// up, manning a mounted gun, dead, or crawling with anything but a heavy MG.
#[must_use]
pub const fn held_weapon_hidden(weapon: i32, e_flags: i32) -> bool {
    if weapon <= 0 {
        return true;
    }
    if e_flags & (EF_ZOOMING | EF_MG42_ACTIVE | EF_AAGUN_ACTIVE | EF_MOUNTEDTANK | EF_DEAD) != 0 {
        return true;
    }
    e_flags & EF_PRONE_MOVING != 0 && !matches!(weapon, 30 | 47 | 49 | 50)
}

/// Team `.skin` of a held weapon (`weaponModel[W_TP_MODEL].skin[team]`, else the default).
#[must_use]
pub fn third_person_skin(team: i32, view: &etgold_models::WeaponViewModel) -> Option<&str> {
    match team {
        1 => view.axis_skin.as_deref().or(view.skin.as_deref()),
        2 => view.allied_skin.as_deref().or(view.skin.as_deref()),
        _ => view.skin.as_deref(),
    }
}

/// Third-person sockets for `weapon`: `(tag_weapon, tag_weapon2)` usage (mortars ride on
/// `tag_weapon2`, akimbo pistols on both hands).
#[must_use]
pub const fn held_weapon_sockets(weapon: i32) -> (bool, bool) {
    match weapon {
        34 | 43 | 51 | 52 => (false, true),
        35 | 36 | 45 | 46 => (true, true),
        _ => (true, false),
    }
}

/// Spawn a static model (and its `tag_flash` flash model, scaled by `flashScale`) under
/// `parent`; returns `(holder, flash node)`. `anchor` is `(entity number, left hand)`.
#[allow(clippy::too_many_arguments)]
pub fn spawn_weapon_model(
    commands: &mut Commands,
    cache: &mut WeaponAssetCache,
    ctx: &mut Q3ModelAssetCtx<'_>,
    parent: Entity,
    model_path: &str,
    skin: Option<&str>,
    flash_path: Option<&str>,
    flash_scale: f32,
    anchor: Option<(i32, bool)>,
) -> Option<(Entity, Option<Entity>)> {
    let vfs = ctx.vfs?;
    let parts = cache.static_parts(model_path, skin, ctx)?;
    let holder = commands
        .spawn((
            Name::new("HeldWeapon"),
            Transform::IDENTITY,
            Visibility::Inherited,
            ChildOf(parent),
        ))
        .id();
    for (mesh, material) in parts.iter() {
        // Held weapons vanish inside the character's own shadow (#213), and sample the character
        // root's `LightgridLit` via `LightgridTemplate` (#366).
        let lit = material.receives_lightgrid(ctx.materials, ctx.q3_materials);
        let entity = material.spawn_lightgrid_child(
            commands,
            mesh.clone(),
            Transform::IDENTITY,
            holder,
            false,
            lit,
        );
        tag_model_deform_entity(commands, entity, mesh, ctx.material_animations);
    }
    let model = cache.model(vfs, model_path);
    let tag = model.and_then(|m| m.interpolate_tag_pose("tag_flash", 0, 0, 0.0));
    let flash = tag.map(|tag| {
        let node = commands
            .spawn((
                Name::new("MuzzleFlash"),
                tag_pose_to_bevy(&tag).with_scale(Vec3::splat(flash_scale)),
                Visibility::Hidden,
                ChildOf(holder),
            ))
            .id();
        if let Some((entity_num, left_hand)) = anchor {
            commands.entity(node).insert(MuzzleAnchor {
                entity_num,
                left_hand,
            });
        }
        if let Some(parts) = flash_path.and_then(|p| cache.static_parts(p, None, ctx)) {
            for (mesh, material) in parts.iter() {
                let entity = material
                    .spawn_mesh(commands, mesh.clone(), Transform::IDENTITY, node)
                    .insert(NotShadowCaster)
                    .id();
                tag_model_deform_entity(commands, entity, mesh, ctx.material_animations);
            }
        }
        node
    });
    Some((holder, flash))
}

/// Asset resources for [`update_held_weapons_system`].
#[derive(bevy::ecs::system::SystemParam)]
pub struct HeldWeaponAssetParams<'w> {
    meshes: ResMut<'w, Assets<Mesh>>,
    materials: ResMut<'w, Assets<StandardMaterial>>,
    q3_materials: ResMut<'w, Assets<Q3EnhancedMaterial>>,
    material_animations: ResMut<'w, Q3MaterialAnimations>,
    images: ResMut<'w, Assets<Image>>,
    textures: ResMut<'w, TextureCache>,
    settings: Res<'w, RenderSettings>,
    material_cache: Option<ResMut<'w, ModelMaterialCache>>,
    loaded_map: Option<Res<'w, LoadedMapAssets>>,
}

impl HeldWeaponAssetParams<'_> {
    /// Model asset context over these resources and `vfs` (shared material templates).
    pub fn ctx<'a>(&'a mut self, vfs: &'a MapVfsResource) -> Q3ModelAssetCtx<'a> {
        Q3ModelAssetCtx {
            meshes: &mut self.meshes,
            materials: &mut self.materials,
            q3_materials: &mut self.q3_materials,
            material_animations: &mut self.material_animations,
            images: &mut self.images,
            textures: &mut self.textures,
            vfs: Some(&*vfs.vfs),
            shaders: Some(&*vfs.shaders),
            settings: &self.settings,
            material_cache: self.material_cache.as_deref_mut(),
        }
    }
}

/// Reusable scratch collections for [`update_held_weapons_system`].
#[derive(Default)]
pub struct HeldWeaponScratch {
    shooters: HashSet<i32>,
    spatial_origins: HashMap<[u32; 3], i32>,
}

/// `PostUpdate`: (re)spawns the held third-person weapon on every character's `tag_weapon`
/// when `CharacterAnimState::weapon` changes, hides it per [`held_weapon_hidden`], and shows the
/// third-person flash model for [`MUZZLE_FLASH_TIME_MS`] after the entity fires.
#[allow(clippy::too_many_arguments)]
pub fn update_held_weapons_system(
    mut commands: Commands,
    frame: Option<Res<LiveFrame>>,
    vfs: Option<Res<MapVfsResource>>,
    mut cache: ResMut<WeaponAssetCache>,
    mut asset_params: HeldWeaponAssetParams,
    mut rigs: Query<(
        Entity,
        &CharacterAnimState,
        &CharacterRig,
        Option<&mut HeldWeapon>,
    )>,
    mut visibility: Query<&mut Visibility>,
    mut scratch: Local<HeldWeaponScratch>,
    mut anchors: Option<ResMut<MuzzleAnchors>>,
) {
    let Some(vfs) = vfs else {
        return;
    };
    cache.sync_vfs(&vfs.vfs);
    let map_ptr = asset_params
        .loaded_map
        .as_deref()
        .and_then(|m| m.bsp.as_ref())
        .map_or(0, |bsp| Arc::as_ptr(bsp) as usize);
    cache.sync_gpu_state(
        map_ptr,
        u64::from(asset_params.textures.epoch()),
        asset_params.settings.preset,
    );
    if let Some(anchors) = anchors.as_deref_mut() {
        anchors.third_person_brass.clear();
    }
    let p = &mut asset_params;
    let mut ctx = Q3ModelAssetCtx {
        meshes: &mut p.meshes,
        materials: &mut p.materials,
        q3_materials: &mut p.q3_materials,
        material_animations: &mut p.material_animations,
        images: &mut p.images,
        textures: &mut p.textures,
        vfs: Some(&*vfs.vfs),
        shaders: Some(&*vfs.shaders),
        settings: &p.settings,
        material_cache: p.material_cache.as_deref_mut(),
    };
    let scratch = &mut *scratch;
    let active_frame = frame.as_deref().filter(|f| f.active);
    let use_recorded_shooters = active_frame.is_some()
        && anchors
            .as_deref()
            .is_some_and(|a| a.frame_shooters_recorded);
    let now_ms = if let Some(f) = active_frame {
        if !use_recorded_shooters {
            collect_frame_shooters_into(
                &f.output,
                &mut scratch.shooters,
                &mut scratch.spatial_origins,
            );
        }
        f.cg_time_ms
    } else {
        if !use_recorded_shooters {
            scratch.shooters.clear();
        }
        0
    };

    for (root, state, rig, held) in &mut rigs {
        let mut fresh = HeldWeapon {
            weapon: -1,
            ..HeldWeapon::default()
        };
        let is_new = held.is_none();
        let mut held = held;
        let held: &mut HeldWeapon = match held.as_deref_mut() {
            Some(h) => h,
            None => &mut fresh,
        };
        if held.weapon != state.weapon || held.team != state.team {
            for entity in held.holders.drain(..) {
                commands.entity(entity).despawn();
            }
            held.flashes.clear();
            held.fired_ms = None;
            held.weapon = state.weapon;
            held.team = state.team;
            held.akimbo = false;
            held.brass = None;
            if state.weapon > 0 {
                let assets = cache.weapon(&vfs.vfs, state.weapon);
                let tp = &assets.file.third_person;
                held.brass =
                    EjectBrassFunc::parse(assets.file.eject_brass_func.as_deref()).map(|func| {
                        ThirdPersonBrass {
                            func,
                            weapon: state.weapon,
                            offset: tp
                                .eject_brass_offset
                                .map_or(glam::Vec3::ZERO, glam::Vec3::from),
                        }
                    });
                let flash_path = tp.flash_model.clone();
                // `CG_AddPlayerWeapon`: team gun skins of the (disguise-flipped) uniform team.
                let skin = third_person_skin(state.team, tp).map(str::to_owned);
                let flash_scale = super::viewmodel::flash_scale(tp.flash_scale);
                if let Some(model) = assets.third_person_model().map(str::to_owned) {
                    let (right, left) = held_weapon_sockets(state.weapon);
                    held.akimbo = right && left;
                    let sockets = [
                        (right, rig.weapon_slot, false),
                        (left, rig.weapon_slot2, held.akimbo),
                    ];
                    for (_, slot, left_hand) in sockets.into_iter().filter(|(used, ..)| *used) {
                        if let Some((holder, flash)) = spawn_weapon_model(
                            &mut commands,
                            &mut cache,
                            &mut ctx,
                            slot,
                            &model,
                            skin.as_deref(),
                            flash_path.as_deref(),
                            flash_scale,
                            Some((state.client_num, left_hand)),
                        ) {
                            held.holders.push(holder);
                            held.flashes.extend(flash.map(|f| (f, left_hand)));
                        }
                    }
                }
            }
        }
        let fired = if use_recorded_shooters {
            anchors
                .as_deref()
                .is_some_and(|a| a.frame_shooters.contains(&state.client_num))
        } else {
            scratch.shooters.contains(&state.client_num)
        };
        if fired {
            held.fired_ms = Some(now_ms);
        }
        if let (Some(anchors), Some(brass)) = (anchors.as_deref_mut(), held.brass) {
            anchors.third_person_brass.insert(state.client_num, brass);
        }
        // Akimbos flash only the firing hand: `EV_FIRE_WEAPONB` the left (`tag_weapon2`) gun.
        let fire_left = anchors
            .as_deref()
            .is_some_and(|a| a.akimbo_fire(state.client_num));
        let hidden = held_weapon_hidden(state.weapon, state.e_flags);
        for &holder in &held.holders {
            if let Ok(mut vis) = visibility.get_mut(holder) {
                let want = if hidden {
                    Visibility::Hidden
                } else {
                    Visibility::Inherited
                };
                vis.set_if_neq(want);
            }
        }
        let flash_on = !hidden
            && held.fired_ms.is_some_and(|t| {
                now_ms.wrapping_sub(t) < MUZZLE_FLASH_TIME_MS.max(1) || t == now_ms
            });
        for &(flash, left_hand) in &held.flashes {
            let this_hand = !held.akimbo || left_hand == fire_left;
            if let Ok(mut vis) = visibility.get_mut(flash) {
                vis.set_if_neq(if flash_on && this_hand {
                    Visibility::Inherited
                } else {
                    Visibility::Hidden
                });
            }
        }
        if is_new {
            commands.entity(root).insert(fresh);
        }
    }
}

/// `PostUpdate` (after transform propagation): records every third-person `tag_flash` position
/// into [`MuzzleAnchors`].
pub fn record_muzzle_anchors_system(
    mut anchors: ResMut<MuzzleAnchors>,
    nodes: Query<(&MuzzleAnchor, &GlobalTransform)>,
) {
    anchors.entities.clear();
    anchors.entities_b.clear();
    for (anchor, transform) in &nodes {
        // The node's local +X is the tag's forward axis (ET +X): the normalized first basis
        // column, sign-corrected for mirrored bases exactly like
        // `to_scale_rotation_translation`, without its full rotation extraction (#218).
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

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_cgame::CGameVfxEvent;

    #[test]
    fn weap_table_matches_reference() {
        assert_eq!(weap_file_path(3).as_deref(), Some("weapons/mp40.weap"));
        assert_eq!(weap_file_name(24), Some("m1_garand"));
        assert_eq!(weap_file_name(25), Some("m1_garand_s"));
        assert_eq!(weap_file_name(40), Some("m1_garand_s"));
        assert_eq!(weap_file_name(47), weap_file_name(30));
        assert_eq!(weap_file_name(53), Some("bazooka"));
        assert_eq!(weap_file_name(0), None);
        assert_eq!(weap_file_name(18), None);
        assert_eq!(weap_file_name(33), None);
        assert_eq!(weap_file_name(99), None);
    }

    #[test]
    fn fallback_uses_weapon_table_models() {
        let mp40 = fallback_weapon_file(3);
        assert_eq!(
            mp40.first_person.model.as_deref(),
            Some("models/weapons2/mp40/v_mp40.md3")
        );
        assert_eq!(
            mp40.third_person.model.as_deref(),
            Some("models/weapons2/mp40/ss_mp40.md3")
        );
        assert_eq!(
            fallback_weapon_file(4).missile_model.as_deref(),
            Some("models/ammo/grenade1.md3")
        );
        assert_eq!(
            missile_model_fallback(43),
            Some("models/multiplayer/mortar/mortar_shell.md3")
        );
        assert_eq!(missile_model_fallback(3), None);
        let assets = WeaponAssets {
            file: mp40,
            anims: Vec::new(),
        };
        assert_eq!(
            assets.pickup_model(),
            Some("models/weapons2/mp40/ss_mp40.md3")
        );
    }

    #[test]
    fn held_weapon_rules() {
        assert!(held_weapon_hidden(0, 0));
        assert!(!held_weapon_hidden(3, 0));
        assert!(held_weapon_hidden(3, EF_ZOOMING));
        assert!(held_weapon_hidden(3, EF_MG42_ACTIVE));
        assert!(held_weapon_hidden(3, EF_DEAD));
        assert!(held_weapon_hidden(3, EF_PRONE_MOVING));
        assert!(!held_weapon_hidden(30, EF_PRONE_MOVING));
        assert_eq!(held_weapon_sockets(3), (true, false));
        assert_eq!(held_weapon_sockets(34), (false, true));
        assert_eq!(held_weapon_sockets(35), (true, true));
    }

    #[test]
    fn akimbo_hands_follow_fire_weapon_b() {
        use etgold_cgame::events::EntityEvent;
        let b = EntityEvent::FireWeaponB.as_raw();
        let a = EntityEvent::FireWeapon.as_raw();
        assert_eq!(akimbo_fire_from_event(b | 0x200), Some(true));
        assert_eq!(akimbo_fire_from_event(a), Some(false));
        assert_eq!(
            akimbo_fire_from_event(EntityEvent::FireWeaponLastShot.as_raw()),
            None
        );
        // Newest fire event of the playerstate ring wins.
        let mut ps = etgold_net::PlayerState {
            event_sequence: 6,
            ..Default::default()
        };
        ps.events = [b, EntityEvent::Jump.as_raw(), a, 0];
        assert_eq!(
            akimbo_fire_from_ps(&ps),
            Some(true),
            "slot 1 is newest: jump"
        );
        ps.events[0] = 0;
        assert_eq!(akimbo_fire_from_ps(&ps), Some(false));
        assert_eq!(
            EjectBrassFunc::parse(Some("machinegunejectbrass")),
            Some(EjectBrassFunc::MachineGun)
        );
        assert_eq!(
            EjectBrassFunc::parse(Some("PanzerFaustEjectBrass")),
            Some(EjectBrassFunc::PanzerFaust)
        );
        assert_eq!(EjectBrassFunc::parse(None), None);
        // Third person: `EV_FIRE_WEAPONB` flashes the left (`tag_weapon2`) pistol.
        let mut anchors = MuzzleAnchors::default();
        anchors.entities.insert(5, (Vec3::X, Vec3::X));
        anchors.entities_b.insert(5, (Vec3::Y, Vec3::X));
        assert_eq!(anchors.anchor(5), Some((Vec3::X, Vec3::X)));
        anchors.akimbo_fire.insert(5, true);
        assert_eq!(anchors.anchor(5), Some((Vec3::Y, Vec3::X)));
        // First person: `tag_flash` for `EV_FIRE_WEAPONB`, `tag_flash2` otherwise.
        anchors.first_person = Some((5, Vec3::Z, Vec3::X));
        anchors.first_person_b = Some((Vec3::NEG_Z, Vec3::X));
        assert_eq!(anchors.anchor(5), Some((Vec3::NEG_Z, Vec3::X)));
        anchors.akimbo_fire.insert(5, false);
        assert_eq!(anchors.anchor(5), Some((Vec3::Z, Vec3::X)));
    }

    #[test]
    fn shooter_pairs_vfx_with_fire_sound() {
        let mut out = CGameOutput::new();
        let origin = glam::Vec3::new(1.0, 2.0, 3.0);
        out.audio.push(CGameAudioEvent::Spatial {
            sound_path: "sound/weapons/mp40/mp40_fire.wav".into(),
            origin,
            entity_num: Some(7),
            volume: 1.0,
            max_distance: 2048.0,
        });
        out.vfx.push(CGameVfxEvent {
            kind: VfxKind::MuzzleFlash,
            origin,
            direction_or_end: glam::Vec3::X,
            scale: 1.0,
            color: [1.0; 4],
            duration_ms: 60,
        });
        assert_eq!(muzzle_flash_shooter(&out, origin), Some(7));
        assert_eq!(muzzle_flash_shooter(&out, glam::Vec3::ZERO), None);
        assert!(frame_shooters(&out).contains(&7));
        let mut anchors = MuzzleAnchors::default();
        anchors.entities.insert(7, (Vec3::ONE, Vec3::X));
        anchors.first_person = Some((2, Vec3::Y, Vec3::Z));
        assert_eq!(anchors.anchor(7), Some((Vec3::ONE, Vec3::X)));
        assert_eq!(anchors.anchor(2), Some((Vec3::Y, Vec3::Z)));
        assert_eq!(anchors.anchor(3), None);
    }

    #[test]
    fn sync_gpu_state_flushes_parts_but_preserves_cpu_caches() {
        let mut cache = WeaponAssetCache::default();
        cache.weapons.insert(3, Arc::new(WeaponAssets::default()));
        cache.models.insert("mp40.md3".to_owned(), None);
        cache.skins.insert("mp40.skin".to_owned(), None);
        cache.sync_gpu_state(100, 1, VisualPreset::Enhanced);
        cache
            .parts
            .insert(("mp40.md3".to_owned(), String::new()), None);
        assert_eq!(cache.parts.len(), 1);

        // Same GPU state keeps cached parts intact.
        cache.sync_gpu_state(100, 1, VisualPreset::Enhanced);
        assert_eq!(cache.parts.len(), 1);

        // Map change flushes GPU parts while retaining CPU definitions/models/skins.
        cache.sync_gpu_state(200, 1, VisualPreset::Enhanced);
        assert!(cache.parts.is_empty());
        assert_eq!(cache.weapons.len(), 1);
        assert_eq!(cache.models.len(), 1);
        assert_eq!(cache.skins.len(), 1);

        // Texture epoch bump (`vid_restart`) and preset change both flush GPU parts.
        cache
            .parts
            .insert(("mp40.md3".to_owned(), String::new()), None);
        cache.sync_gpu_state(200, 2, VisualPreset::Enhanced);
        assert!(cache.parts.is_empty());

        cache
            .parts
            .insert(("mp40.md3".to_owned(), String::new()), None);
        cache.sync_gpu_state(200, 2, VisualPreset::Classic);
        assert!(cache.parts.is_empty());
    }
}

//! Skeletal `.char` / `.mdm` / `.mdx` player characters driven by the networked
//! `legsAnim` / `torsoAnim` indices (`CG_Player`, `CG_PlayerAnimation`, `CG_PlayerAngles`) (#82).
//!
//! Integration: spawn with [`spawn_player_character`] under a live-entity root whose
//! `Transform` carries only the entity origin (rotation identity), then write the entity state
//! into [`CharacterAnimState`] every frame. [`animate_characters_system`] runs the lerp frames,
//! CPU-skins the `.mdm`, yaws the body and places the head and `md3_*` accessories on their tags.

use std::collections::HashMap;
use std::sync::Arc;

use bevy::prelude::*;
use etgold_models::animscript::{cond, movetype};
use etgold_models::character::angle_subtract;
use etgold_models::{
    AccessoryKind, AnimConditions, LerpFrame, LerpPart, LoadedCharacter, PlayerAngleInput,
    PlayerAngles, Swing, TagTransform, angles_to_axis, skin_surface,
};
use etgold_vfs::Vfs;
use tracing::{debug, warn};

use super::lighting::LightgridLit;
use super::models::{
    ModelMaterial, Q3ModelAssetCtx, et_axis_to_bevy_rotation, evaluated_mesh_to_bevy_mesh,
    md3_parts_q3, model_material_q3, tag_transform_to_bevy, update_bevy_mesh_in_place,
};
use crate::ui::vfs_assets::rank_icon_path;

/// `EF_DEAD`.
pub const EF_DEAD: i32 = 0x0000_0001;
/// `EF_CROUCHING`.
pub const EF_CROUCHING: i32 = 0x0000_0010;
/// `EF_FIRING`.
pub const EF_FIRING: i32 = 0x0000_0080;
/// `EF_ZOOMING`.
pub const EF_ZOOMING: i32 = 0x0004_0000;
/// `EF_PRONE`.
pub const EF_PRONE: i32 = 0x0008_0000;

/// Loaded characters keyed by lower-cased `.char` path (`None` = failed, don't retry).
#[derive(Resource, Default)]
pub struct CharacterCache {
    characters: HashMap<String, Option<Arc<LoadedCharacter>>>,
}

impl CharacterCache {
    /// Load (once) and return the character for `char_path`.
    pub fn get_or_load(&mut self, vfs: &Vfs, char_path: &str) -> Option<Arc<LoadedCharacter>> {
        self.characters
            .entry(char_path.to_ascii_lowercase())
            .or_insert_with(|| match LoadedCharacter::load_from_vfs(vfs, char_path) {
                Ok(character) => {
                    for w in &character.warnings {
                        debug!(char_path, warning = %w, "character load warning");
                    }
                    Some(Arc::new(character))
                }
                Err(err) => {
                    warn!(char_path, %err, "failed to load character");
                    None
                }
            })
            .clone()
    }

    /// Forget every cached character (e.g. after a VFS / mod change).
    pub fn clear(&mut self) {
        self.characters.clear();
    }
}

/// Networked inputs and runtime animation state of one player character.
#[derive(Component, Debug, Clone)]
pub struct CharacterAnimState {
    /// `.char` path this rig was built from.
    pub char_path: String,
    /// Client number (`commands[client % n]` script selection).
    pub client_num: i32,
    /// `entityState_t::legsAnim` (with toggle bit).
    pub legs_anim: i32,
    /// `entityState_t::torsoAnim` (with toggle bit).
    pub torso_anim: i32,
    /// Interpolated view angles (`lerpAngles`, degrees).
    pub view_angles: glam::Vec3,
    /// `entityState_t::angles2[YAW]` (movement direction offset).
    pub move_yaw: f32,
    /// `entityState_t::eFlags`.
    pub e_flags: i32,
    /// `entityState_t::weapon`.
    pub weapon: i32,
    /// Ground velocity (units/s, ET Z-up) used for locomotion playback speed.
    pub velocity: glam::Vec3,
    /// Output: legs yaw (degrees).
    pub legs_yaw: f32,
    /// Output: torso yaw (degrees).
    pub torso_yaw: f32,
    /// Output: torso pitch (degrees).
    pub torso_pitch: f32,
    /// Legs lerp frame.
    pub legs: LerpFrame,
    /// Torso lerp frame.
    pub torso: LerpFrame,
    /// Yaw/pitch swing state.
    pub angles: PlayerAngles,
}

impl CharacterAnimState {
    /// Fresh state for `char_path`.
    #[must_use]
    pub fn new(char_path: impl Into<String>, client_num: i32) -> Self {
        Self {
            char_path: char_path.into(),
            client_num,
            legs_anim: 0,
            torso_anim: 0,
            view_angles: glam::Vec3::ZERO,
            move_yaw: 0.0,
            e_flags: 0,
            weapon: 0,
            velocity: glam::Vec3::ZERO,
            legs_yaw: 0.0,
            torso_yaw: 0.0,
            torso_pitch: 0.0,
            legs: LerpFrame::default(),
            torso: LerpFrame::default(),
            angles: PlayerAngles::default(),
        }
    }

    /// Copy the networked fields of an entity (`legsAnim`, `torsoAnim`, `lerpAngles`,
    /// `angles2[YAW]`, `eFlags`, `weapon`, velocity).
    #[allow(clippy::too_many_arguments)]
    pub fn set_entity_state(
        &mut self,
        legs_anim: i32,
        torso_anim: i32,
        view_angles: glam::Vec3,
        move_yaw: f32,
        e_flags: i32,
        weapon: i32,
        velocity: glam::Vec3,
    ) {
        self.legs_anim = legs_anim;
        self.torso_anim = torso_anim;
        self.view_angles = view_angles;
        self.move_yaw = move_yaw;
        self.e_flags = e_flags;
        self.weapon = weapon;
        self.velocity = velocity;
    }
}

#[derive(Debug, Clone)]
enum AttachKind {
    /// HUD head on `tag_head` (rotated by the relative head angles).
    Head,
    /// Body tag.
    Body(&'static str),
    /// Head accessory on the head model's `tag_mouth`.
    HeadAccessory,
}

#[derive(Debug, Clone)]
struct RigAttachment {
    entity: Entity,
    kind: AttachKind,
}

/// The spawned render pieces of a character (on the live-entity root).
#[derive(Component, Debug, Clone)]
pub struct CharacterRig {
    /// Shared character assets.
    pub character: Arc<LoadedCharacter>,
    /// Child carrying the legs yaw; every mesh hangs under it.
    pub pivot: Entity,
    /// Node placed on `tag_weapon` every frame (third-person held weapon socket).
    pub weapon_slot: Entity,
    /// Node placed on `tag_weapon2` every frame (left hand: akimbo, mortars).
    pub weapon_slot2: Entity,
    surfaces: Vec<(usize, Handle<Mesh>)>,
    attachments: Vec<RigAttachment>,
    head_mouth: Option<TagTransform>,
}

/// Shader path for a player's 3D rank badge accessory (`AccessoryKind::Rank`, `rankicons[rank]`).
/// Returns `None` for rank 0 (privates wear no insignia).
#[must_use]
pub fn rank_badge_shader(rank: u8) -> Option<String> {
    rank_icon_path(rank)
}

fn spawn_attachment(
    commands: &mut Commands,
    pivot: Entity,
    parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    kind: AttachKind,
    ctx: &Q3ModelAssetCtx<'_>,
    out: &mut Vec<RigAttachment>,
) {
    if parts.is_empty() {
        return;
    }
    let entity = commands
        .spawn((Transform::IDENTITY, Visibility::Inherited, ChildOf(pivot)))
        .id();
    for (mesh, material) in parts {
        let lit = material
            .receives_lightgrid(ctx.materials, ctx.q3_materials)
            .then(|| LightgridLit::new(material.base_color(ctx.materials, ctx.q3_materials)));
        material.spawn_child(commands, mesh, Transform::IDENTITY, entity, true, lit);
    }
    out.push(RigAttachment { entity, kind });
}

/// Build meshes + materials for an `AccessoryKind::Rank` badge using the player's rank shader.
fn rank_accessory_parts(
    model: &etgold_models::Md3Model,
    rank_shader: &str,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Vec<(Handle<Mesh>, ModelMaterial)> {
    let mut parts = Vec::new();
    for idx in 0..model.surfaces.len() {
        let Ok(eval) = model.evaluate_surface(idx, 0, 0, 0.0) else {
            continue;
        };
        let Some(material) = model_material_q3(ctx, rank_shader) else {
            continue;
        };
        parts.push((ctx.meshes.add(evaluated_mesh_to_bevy_mesh(&eval)), material));
    }
    parts
}

/// Spawn a skeletal character for `char_path` under `root` and insert [`CharacterAnimState`] +
/// [`CharacterRig`] on `root`. Returns `false` (spawning nothing) when the character cannot be
/// loaded, so the caller can keep its placeholder.
#[allow(clippy::too_many_arguments)]
pub fn spawn_player_character(
    commands: &mut Commands,
    ctx: &mut Q3ModelAssetCtx<'_>,
    cache: &mut CharacterCache,
    root: Entity,
    char_path: &str,
    client_num: i32,
    rank: u8,
) -> bool {
    let Some(vfs) = ctx.vfs else {
        return false;
    };
    let Some(character) = cache.get_or_load(vfs, char_path) else {
        return false;
    };
    let Some(skeleton) = character.reference_skeleton() else {
        return false;
    };
    let Ok(pose) = skeleton.evaluate_pose(0, 0, 0.0, 0, 0, 0.0, glam::Vec3::ZERO) else {
        return false;
    };

    let pivot = commands
        .spawn((
            Name::new("CharacterPivot"),
            Transform::IDENTITY,
            Visibility::Inherited,
            ChildOf(root),
        ))
        .id();

    let mut surfaces = Vec::new();
    for (idx, surface) in character.mesh.surfaces.iter().enumerate() {
        let shader = character
            .skin
            .as_ref()
            .and_then(|s| s.get(&surface.name))
            .unwrap_or(surface.shader.as_str());
        let Some(material) = model_material_q3(ctx, shader) else {
            continue;
        };
        let Ok(eval) = skin_surface(surface, &pose) else {
            continue;
        };
        let mesh = ctx.meshes.add(evaluated_mesh_to_bevy_mesh(&eval));
        let lit = material
            .receives_lightgrid(ctx.materials, ctx.q3_materials)
            .then(|| LightgridLit::new(material.base_color(ctx.materials, ctx.q3_materials)));
        material.spawn_child(
            commands,
            mesh.clone(),
            Transform::IDENTITY,
            pivot,
            true,
            lit,
        );
        surfaces.push((idx, mesh));
    }
    if surfaces.is_empty() {
        commands.entity(pivot).despawn();
        return false;
    }

    let mut attachments = Vec::new();
    let mut head_mouth = None;
    if let Some((head, head_skin)) = &character.head {
        head_mouth = head.interpolate_tag("tag_mouth", 0, 0, 0.0);
        let parts = md3_parts_q3(head, 0, head_skin.as_ref(), ctx);
        spawn_attachment(
            commands,
            pivot,
            parts,
            AttachKind::Head,
            ctx,
            &mut attachments,
        );
    }
    for acc in &character.accessories {
        if acc.kind == AccessoryKind::Rank {
            let Some(shader) = rank_badge_shader(rank) else {
                continue;
            };
            let kind = if head_mouth.is_some() {
                AttachKind::HeadAccessory
            } else {
                AttachKind::Head
            };
            let parts = rank_accessory_parts(&acc.model, &shader, ctx);
            spawn_attachment(commands, pivot, parts, kind, ctx, &mut attachments);
            continue;
        }
        let kind = if acc.kind.on_head() {
            if head_mouth.is_none() {
                continue;
            }
            AttachKind::HeadAccessory
        } else {
            AttachKind::Body(acc.kind.tag())
        };
        let parts = md3_parts_q3(&acc.model, 0, acc.skin.as_ref(), ctx);
        spawn_attachment(commands, pivot, parts, kind, ctx, &mut attachments);
    }

    let weapon_slot = commands
        .spawn((
            Name::new("tag_weapon"),
            Transform::IDENTITY,
            Visibility::Inherited,
            ChildOf(pivot),
        ))
        .id();
    let weapon_slot2 = commands
        .spawn((
            Name::new("tag_weapon2"),
            Transform::IDENTITY,
            Visibility::Inherited,
            ChildOf(pivot),
        ))
        .id();

    commands.entity(root).insert((
        CharacterAnimState::new(char_path, client_num),
        CharacterRig {
            character,
            pivot,
            weapon_slot,
            weapon_slot2,
            surfaces,
            attachments,
            head_mouth,
        },
    ));
    true
}

/// Advance animations, skin meshes and place attachments for every [`CharacterRig`].
pub fn animate_characters_system(
    time: Res<Time>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut rigs: Query<(&mut CharacterAnimState, &CharacterRig)>,
    mut transforms: Query<&mut Transform, Without<CharacterRig>>,
) {
    let now_ms = (time.elapsed_secs_f64() * 1000.0) as i32;
    let frametime_ms = time.delta_secs() * 1000.0;
    for (mut state, rig) in &mut rigs {
        let state = &mut *state;
        let ch = &*rig.character;
        let anims = &ch.animations;

        let legs_def = anims.get(state.legs_anim);
        let idle_bits = (1 << movetype::IDLE) | (1 << movetype::IDLECR);
        let idle = legs_def.is_none_or(|a| a.movetype & idle_bits != 0);
        let dead = state.e_flags & EF_DEAD != 0;
        let input = PlayerAngleInput {
            view_angles: state.view_angles,
            move_yaw: state.move_yaw,
            idle,
            strafing: legs_def.is_some_and(|a| a.name.contains("strafe")),
            firing: state.e_flags & EF_FIRING != 0,
            locked: dead,
            prone: state.e_flags & EF_PRONE != 0,
            swing_speed: 0.1,
            frametime_ms,
        };
        let (legs_angles, torso_angles, head_angles) = state.angles.update(&input);
        state.legs_yaw = legs_angles.y;
        state.torso_yaw = torso_angles.y;
        state.torso_pitch = torso_angles.x;

        // Local turn shuffle (`CG_PlayerAnimation`: legs yawing -> TURNLEFT / TURNRIGHT).
        let mut legs_anim = state.legs_anim;
        if !dead
            && idle
            && state.angles.legs_yawing != Swing::None
            && let Some(script) = &ch.script
        {
            let mut conds = AnimConditions::default();
            conds.set(cond::WEAPON, state.weapon);
            if state.e_flags & EF_CROUCHING != 0 {
                conds.set(cond::CROUCHING, 1);
            }
            if state.e_flags & EF_ZOOMING != 0 {
                conds.set_bit(cond::GEN_BITFLAG, 0);
            }
            let mt = if state.angles.legs_yawing == Swing::Right {
                movetype::TURNRIGHT
            } else {
                movetype::TURNLEFT
            };
            if let Some(turn) = script.get_animation(&conds, 0, mt, state.client_num) {
                legs_anim = turn as i32;
            }
        }

        let speed = glam::Vec2::new(state.velocity.x, state.velocity.y).length();
        let (legs, torso) = (&mut state.legs, &mut state.torso);
        legs.run(
            anims,
            legs_anim,
            now_ms,
            LerpPart::Legs,
            Some(speed),
            Some(&*torso),
        );
        torso.run(
            anims,
            state.torso_anim,
            now_ms,
            LerpPart::Torso,
            Some(speed),
            Some(&*legs),
        );

        let torso_offset = glam::Vec3::new(
            angle_subtract(torso_angles.x, legs_angles.x),
            angle_subtract(torso_angles.y, legs_angles.y),
            0.0,
        );
        let Ok(pose) = ch.evaluate_pose(&state.legs, &state.torso, torso_offset) else {
            continue;
        };
        for (idx, handle) in &rig.surfaces {
            if let Some(surface) = ch.mesh.surfaces.get(*idx)
                && let Ok(eval) = skin_surface(surface, &pose)
                && let Some(mut mesh) = meshes.get_mut(handle)
            {
                update_bevy_mesh_in_place(&mut mesh, &eval);
            }
        }

        if let Ok(mut pivot) = transforms.get_mut(rig.pivot) {
            pivot.rotation =
                et_axis_to_bevy_rotation(angles_to_axis(glam::Vec3::new(0.0, legs_angles.y, 0.0)));
        }

        // Head: `CG_PositionRotatedEntityOnTag(head, body, "tag_head")` with head angles
        // relative to the torso.
        let head_rel = glam::Vec3::new(
            angle_subtract(head_angles.x, torso_angles.x),
            angle_subtract(head_angles.y, torso_angles.y),
            angle_subtract(head_angles.z, torso_angles.z),
        );
        let head_tag = ch.mesh.evaluate_tag("tag_head", &pose).ok().map(|tag| {
            tag.compose(&TagTransform {
                name: String::new(),
                origin: glam::Vec3::ZERO,
                axis: angles_to_axis(head_rel),
            })
        });
        for attachment in &rig.attachments {
            let tag = match &attachment.kind {
                AttachKind::Head => head_tag.clone(),
                AttachKind::Body(name) => ch.mesh.evaluate_tag(name, &pose).ok(),
                AttachKind::HeadAccessory => head_tag
                    .as_ref()
                    .zip(rig.head_mouth.as_ref())
                    .map(|(head, mouth)| head.compose(mouth)),
            };
            if let (Some(tag), Ok(mut transform)) = (tag, transforms.get_mut(attachment.entity)) {
                *transform = tag_transform_to_bevy(&tag);
            }
        }
        // Held weapon sockets (`CG_PositionEntityOnTag(&gun, parent, "tag_weapon")`).
        for (slot, name) in [
            (rig.weapon_slot, "tag_weapon"),
            (rig.weapon_slot2, "tag_weapon2"),
        ] {
            if let (Ok(tag), Ok(mut transform)) =
                (ch.mesh.evaluate_tag(name, &pose), transforms.get_mut(slot))
            {
                *transform = tag_transform_to_bevy(&tag);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anim_state_copies_entity_fields() {
        let mut s = CharacterAnimState::new("characters/temperate/axis/soldier.char", 3);
        s.set_entity_state(
            87 | etgold_models::ANIM_TOGGLEBIT,
            175,
            glam::Vec3::new(5.0, 90.0, 0.0),
            45.0,
            EF_CROUCHING,
            34,
            glam::Vec3::new(10.0, 0.0, 0.0),
        );
        assert_eq!(s.legs_anim & !etgold_models::ANIM_TOGGLEBIT, 87);
        assert_eq!(s.torso_anim, 175);
        assert_eq!(s.weapon, 34);
        assert_eq!(s.legs.animation, None);
    }

    #[test]
    fn missing_characters_are_cached_as_failures() {
        let root = std::env::temp_dir().join("etgold_client_empty_vfs");
        std::fs::create_dir_all(root.join("etmain")).unwrap();
        let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain")).unwrap();
        let mut cache = CharacterCache::default();
        assert!(cache.get_or_load(&vfs, "characters/none.char").is_none());
        assert!(cache.characters.contains_key("characters/none.char"));
    }

    #[test]
    fn rank_badge_shader_maps_non_private_ranks() {
        assert_eq!(rank_badge_shader(0), None);
        assert_eq!(rank_badge_shader(1).as_deref(), Some("gfx/hud/ranks/rank2"));
        assert_eq!(
            rank_badge_shader(10).as_deref(),
            Some("gfx/hud/ranks/rank11")
        );
        assert_eq!(rank_badge_shader(11), None);
    }
}

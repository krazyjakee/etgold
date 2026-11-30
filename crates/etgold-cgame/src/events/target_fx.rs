//! `EV_EFFECT` / `target_effect` debris, fire, explosion, gore, and smoke effects.

use etgold_net::EntityState;
use glam::Vec3;

use crate::engine_api::{
    CGameAudioEvent, CGameDecalEvent, CGameLightEvent, CGameOutput, CGameVfxEvent, DecalKind,
    VfxKind,
};

/// `target_effect` spawnflag: fire (`CG_MissileHitWall(WP_DYNAMITE)`, nothing else).
const TARGET_EFFECT_FIRE: i32 = 1;
/// `target_effect` spawnflag: explosion sprite, sound and burn mark.
const TARGET_EFFECT_EXPLODE: i32 = 2;
/// `target_effect` spawnflags forcing the black smoke puffs (`eventParm & 7`).
const TARGET_EFFECT_SMOKE_MASK: i32 = 7;
/// `target_effect` spawnflag: rubble (`CG_Explode` with the `CS_TARGETEFFECT` shader).
const TARGET_EFFECT_RUBBLE: i32 = 8;
/// `target_effect` spawnflag: gore.
const TARGET_EFFECT_GORE: i32 = 16;
/// `target_effect` spawnflag: debris trails (`CG_AddDebris`).
const TARGET_EFFECT_DEBRIS: i32 = 64;

/// Debris material of `CG_Explodef` (`FXTYPE_*` in `bg_public.h`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DebrisMaterial {
    Wood,
    Glass,
    Metal,
    Gibs,
    Brick,
    Stone,
    Fabric,
}

impl DebrisMaterial {
    /// Material of an `FXTYPE_*` value (`target_effect` / `func_explosive` `type`, networked in
    /// `frame`); out-of-range values are wood, the `FXTYPE_WOOD = 0` default.
    #[must_use]
    pub const fn from_fx_type(fx_type: i32) -> Self {
        match fx_type {
            1 => Self::Glass,
            2 => Self::Metal,
            3 => Self::Gibs,
            4 => Self::Brick,
            5 => Self::Stone,
            6 => Self::Fabric,
            _ => Self::Wood,
        }
    }

    /// Material a debris shader name (`CS_TARGETEFFECT`, `textures/<name>`) depicts, from the
    /// stock texture-folder / name keywords; `None` when the name says nothing about it.
    #[must_use]
    pub fn from_shader_name(name: &str) -> Option<Self> {
        let name = name.trim().to_ascii_lowercase();
        if name.is_empty() {
            return None;
        }
        const KEYWORDS: [(&str, DebrisMaterial); 18] = [
            ("glass", DebrisMaterial::Glass),
            ("window", DebrisMaterial::Glass),
            ("wood", DebrisMaterial::Wood),
            ("plank", DebrisMaterial::Wood),
            ("crate", DebrisMaterial::Wood),
            ("metal", DebrisMaterial::Metal),
            ("steel", DebrisMaterial::Metal),
            ("iron", DebrisMaterial::Metal),
            ("rust", DebrisMaterial::Metal),
            ("brick", DebrisMaterial::Brick),
            ("stone", DebrisMaterial::Stone),
            ("rock", DebrisMaterial::Stone),
            ("rubble", DebrisMaterial::Stone),
            ("concrete", DebrisMaterial::Stone),
            ("plaster", DebrisMaterial::Stone),
            ("fabric", DebrisMaterial::Fabric),
            ("cloth", DebrisMaterial::Fabric),
            ("canvas", DebrisMaterial::Fabric),
        ];
        KEYWORDS
            .iter()
            .find(|(keyword, _)| name.contains(keyword))
            .map(|&(_, material)| material)
    }

    /// Debris material of an `EV_EFFECT` rubble burst: the `CS_TARGETEFFECT` shader (which
    /// retextures the debris in `CG_Explode`) when it names a material, else `fx_type`.
    #[must_use]
    pub fn for_target_effect(shader: &str, fx_type: i32) -> Self {
        Self::from_shader_name(shader).unwrap_or_else(|| Self::from_fx_type(fx_type))
    }

    /// RGBA tint of this material's debris particles.
    #[must_use]
    pub const fn tint(self) -> [f32; 4] {
        match self {
            Self::Wood => [0.55, 0.4, 0.24, 1.0],
            Self::Glass => [0.85, 0.92, 1.0, 0.7],
            Self::Metal => [0.6, 0.62, 0.66, 1.0],
            Self::Gibs => [0.5, 0.05, 0.04, 1.0],
            Self::Brick => [0.62, 0.3, 0.22, 1.0],
            Self::Stone => [0.62, 0.6, 0.56, 1.0],
            Self::Fabric => [0.55, 0.5, 0.42, 1.0],
        }
    }

    /// Break / bounce sound of this material's debris (`LEBS_*` stand-in).
    #[must_use]
    pub const fn sound(self) -> &'static str {
        match self {
            Self::Wood | Self::Fabric => "sound/world/boardbreak.wav",
            Self::Glass => "sound/world/glassbreak1.wav",
            Self::Metal => "sound/world/metalbreak.wav",
            Self::Gibs => "sound/player/gib.wav",
            Self::Brick | Self::Stone => "sound/world/debris1.wav",
        }
    }
}

/// `CG_Effect` (`EV_EFFECT` from `target_effect` / `G_Script` effects): `flags` are the
/// entity's spawnflags; `shader` is `CS_TARGETEFFECT`, the debris shader of rubble bursts.
pub(super) fn push_target_effect(
    flags: i32,
    ent: &EntityState,
    origin: Vec3,
    shader: &str,
    out: &mut CGameOutput,
) {
    // `VectorSet(dir, 0, 0, 1)`: every effect goes straight up.
    let up = Vec3::Z;
    if flags & TARGET_EFFECT_FIRE != 0 {
        // `CG_MissileHitWall(WP_DYNAMITE, ...)` and nothing else.
        out.vfx.push(CGameVfxEvent {
            kind: VfxKind::Explosion,
            origin,
            direction_or_end: up,
            scale: 2.0,
            color: [1.0, 0.65, 0.2, 1.0],
            duration_ms: 800,
        });
        out.decals.push(CGameDecalEvent {
            kind: DecalKind::BlastScorch,
            origin,
            normal: up,
            radius: 64.0,
        });
        out.lights.push(CGameLightEvent {
            origin,
            color: [1.0, 0.55, 0.18],
            radius: 450.0,
            duration_ms: 350,
        });
        out.audio.push(CGameAudioEvent::Spatial {
            sound_path: "sound/weapons/dynamite/dynamite_expl.wav".to_owned(),
            origin,
            entity_num: None,
            volume: 1.0,
            max_distance: 3200.0,
        });
        return;
    }
    if flags & TARGET_EFFECT_SMOKE_MASK != 0 {
        // Five `blacksmokeanim` puffs rising for ~3.5 s.
        out.vfx.push(CGameVfxEvent {
            kind: VfxKind::SmokePlume,
            origin: origin + up * 64.0,
            direction_or_end: up,
            scale: 1.6,
            color: [0.12, 0.12, 0.12, 0.85],
            duration_ms: 3500,
        });
    }
    if flags & TARGET_EFFECT_EXPLODE != 0 {
        out.vfx.push(CGameVfxEvent {
            kind: VfxKind::Explosion,
            origin: origin + up * 16.0,
            direction_or_end: up,
            scale: 1.6,
            color: [1.0, 0.65, 0.2, 1.0],
            duration_ms: 500,
        });
        out.decals.push(CGameDecalEvent {
            kind: DecalKind::BlastScorch,
            origin,
            normal: up,
            radius: 64.0,
        });
        out.lights.push(CGameLightEvent {
            origin,
            color: [1.0, 0.55, 0.18],
            radius: 380.0,
            duration_ms: 300,
        });
        out.audio.push(CGameAudioEvent::Spatial {
            sound_path: "sound/weapons/rocket/rocket_expl.wav".to_owned(),
            origin,
            entity_num: None,
            volume: 1.0,
            max_distance: 3200.0,
        });
    }
    if flags & TARGET_EFFECT_RUBBLE != 0 {
        // `CG_Explode(cent, origin, angles2 or 0, CS_TARGETEFFECT shader)`: the shader
        // retextures the debris, so it picks the material of the burst here.
        let material = DebrisMaterial::for_target_effect(shader, ent.frame);
        let dir = ent.angles2.normalize_or_zero();
        let dir = if dir == Vec3::ZERO { up } else { dir };
        // `CG_Explodef` piece counts grow with `density` (the entity's health / mass).
        let mass = ent.density.max(0) as f32;
        out.vfx.push(CGameVfxEvent {
            kind: VfxKind::MortarBlast,
            origin,
            direction_or_end: dir,
            scale: (1.0 + mass / 250.0).clamp(1.0, 3.0),
            color: material.tint(),
            duration_ms: 700,
        });
        out.vfx.push(CGameVfxEvent {
            kind: VfxKind::ImpactSparks,
            origin,
            direction_or_end: dir,
            scale: (1.0 + mass / 100.0).clamp(1.0, 2.5),
            color: material.tint(),
            duration_ms: 550,
        });
        // `dl_intensity = 0`: no explosion sound, only the pieces' material bounce sounds.
        out.audio.push(CGameAudioEvent::Spatial {
            sound_path: material.sound().to_owned(),
            origin,
            entity_num: None,
            volume: 0.6,
            max_distance: 1280.0,
        });
    }
    if flags & TARGET_EFFECT_GORE != 0 {
        out.vfx.push(CGameVfxEvent {
            kind: VfxKind::Gibs,
            origin,
            direction_or_end: up,
            scale: 0.6,
            color: [0.5, 0.05, 0.04, 1.0],
            duration_ms: 5000,
        });
    }
    if flags & TARGET_EFFECT_DEBRIS != 0 {
        out.vfx.push(CGameVfxEvent {
            kind: VfxKind::ImpactSparks,
            origin,
            direction_or_end: up,
            scale: 1.2,
            color: [0.1, 0.1, 0.1, 0.9],
            duration_ms: 1400,
        });
    }
}

/// `bytedirs[NUMVERTEXNORMALS]` (`q_math.c`).
const BYTEDIRS: [[f32; 3]; 162] = [
    [-0.525731, 0.000000, 0.850651],
    [-0.442863, 0.238856, 0.864188],
    [-0.295242, 0.000000, 0.955423],
    [-0.309017, 0.500000, 0.809017],
    [-0.162460, 0.262866, 0.951056],
    [0.000000, 0.000000, 1.000000],
    [0.000000, 0.850651, 0.525731],
    [-0.147621, 0.716567, 0.681718],
    [0.147621, 0.716567, 0.681718],
    [0.000000, 0.525731, 0.850651],
    [0.309017, 0.500000, 0.809017],
    [0.525731, 0.000000, 0.850651],
    [0.295242, 0.000000, 0.955423],
    [0.442863, 0.238856, 0.864188],
    [0.162460, 0.262866, 0.951056],
    [-0.681718, 0.147621, 0.716567],
    [-0.809017, 0.309017, 0.500000],
    [-0.587785, 0.425325, 0.688191],
    [-0.850651, 0.525731, 0.000000],
    [-0.864188, 0.442863, 0.238856],
    [-0.716567, 0.681718, 0.147621],
    [-0.688191, 0.587785, 0.425325],
    [-0.500000, 0.809017, 0.309017],
    [-0.238856, 0.864188, 0.442863],
    [-0.425325, 0.688191, 0.587785],
    [-0.716567, 0.681718, -0.147621],
    [-0.500000, 0.809017, -0.309017],
    [-0.525731, 0.850651, 0.000000],
    [0.000000, 0.850651, -0.525731],
    [-0.238856, 0.864188, -0.442863],
    [0.000000, 0.955423, -0.295242],
    [-0.262866, 0.951056, -0.162460],
    [0.000000, 1.000000, 0.000000],
    [0.000000, 0.955423, 0.295242],
    [-0.262866, 0.951056, 0.162460],
    [0.238856, 0.864188, 0.442863],
    [0.262866, 0.951056, 0.162460],
    [0.500000, 0.809017, 0.309017],
    [0.238856, 0.864188, -0.442863],
    [0.262866, 0.951056, -0.162460],
    [0.500000, 0.809017, -0.309017],
    [0.850651, 0.525731, 0.000000],
    [0.716567, 0.681718, 0.147621],
    [0.716567, 0.681718, -0.147621],
    [0.525731, 0.850651, 0.000000],
    [0.425325, 0.688191, 0.587785],
    [0.864188, 0.442863, 0.238856],
    [0.688191, 0.587785, 0.425325],
    [0.809017, 0.309017, 0.500000],
    [0.681718, 0.147621, 0.716567],
    [0.587785, 0.425325, 0.688191],
    [0.955423, 0.295242, 0.000000],
    [1.000000, 0.000000, 0.000000],
    [0.951056, 0.162460, 0.262866],
    [0.850651, -0.525731, 0.000000],
    [0.955423, -0.295242, 0.000000],
    [0.864188, -0.442863, 0.238856],
    [0.951056, -0.162460, 0.262866],
    [0.809017, -0.309017, 0.500000],
    [0.681718, -0.147621, 0.716567],
    [0.850651, 0.000000, 0.525731],
    [0.864188, 0.442863, -0.238856],
    [0.809017, 0.309017, -0.500000],
    [0.951056, 0.162460, -0.262866],
    [0.525731, 0.000000, -0.850651],
    [0.681718, 0.147621, -0.716567],
    [0.681718, -0.147621, -0.716567],
    [0.850651, 0.000000, -0.525731],
    [0.809017, -0.309017, -0.500000],
    [0.864188, -0.442863, -0.238856],
    [0.951056, -0.162460, -0.262866],
    [0.147621, 0.716567, -0.681718],
    [0.309017, 0.500000, -0.809017],
    [0.425325, 0.688191, -0.587785],
    [0.442863, 0.238856, -0.864188],
    [0.587785, 0.425325, -0.688191],
    [0.688191, 0.587785, -0.425325],
    [-0.147621, 0.716567, -0.681718],
    [-0.309017, 0.500000, -0.809017],
    [0.000000, 0.525731, -0.850651],
    [-0.525731, 0.000000, -0.850651],
    [-0.442863, 0.238856, -0.864188],
    [-0.295242, 0.000000, -0.955423],
    [-0.162460, 0.262866, -0.951056],
    [0.000000, 0.000000, -1.000000],
    [0.295242, 0.000000, -0.955423],
    [0.162460, 0.262866, -0.951056],
    [-0.442863, -0.238856, -0.864188],
    [-0.309017, -0.500000, -0.809017],
    [-0.162460, -0.262866, -0.951056],
    [0.000000, -0.850651, -0.525731],
    [-0.147621, -0.716567, -0.681718],
    [0.147621, -0.716567, -0.681718],
    [0.000000, -0.525731, -0.850651],
    [0.309017, -0.500000, -0.809017],
    [0.442863, -0.238856, -0.864188],
    [0.162460, -0.262866, -0.951056],
    [0.238856, -0.864188, -0.442863],
    [0.500000, -0.809017, -0.309017],
    [0.425325, -0.688191, -0.587785],
    [0.716567, -0.681718, -0.147621],
    [0.688191, -0.587785, -0.425325],
    [0.587785, -0.425325, -0.688191],
    [0.000000, -0.955423, -0.295242],
    [0.000000, -1.000000, 0.000000],
    [0.262866, -0.951056, -0.162460],
    [0.000000, -0.850651, 0.525731],
    [0.000000, -0.955423, 0.295242],
    [0.238856, -0.864188, 0.442863],
    [0.262866, -0.951056, 0.162460],
    [0.500000, -0.809017, 0.309017],
    [0.716567, -0.681718, 0.147621],
    [0.525731, -0.850651, 0.000000],
    [-0.238856, -0.864188, -0.442863],
    [-0.500000, -0.809017, -0.309017],
    [-0.262866, -0.951056, -0.162460],
    [-0.850651, -0.525731, 0.000000],
    [-0.716567, -0.681718, -0.147621],
    [-0.716567, -0.681718, 0.147621],
    [-0.525731, -0.850651, 0.000000],
    [-0.500000, -0.809017, 0.309017],
    [-0.238856, -0.864188, 0.442863],
    [-0.262866, -0.951056, 0.162460],
    [-0.864188, -0.442863, 0.238856],
    [-0.809017, -0.309017, 0.500000],
    [-0.688191, -0.587785, 0.425325],
    [-0.681718, -0.147621, 0.716567],
    [-0.442863, -0.238856, 0.864188],
    [-0.587785, -0.425325, 0.688191],
    [-0.309017, -0.500000, 0.809017],
    [-0.147621, -0.716567, 0.681718],
    [-0.425325, -0.688191, 0.587785],
    [-0.162460, -0.262866, 0.951056],
    [0.442863, -0.238856, 0.864188],
    [0.162460, -0.262866, 0.951056],
    [0.309017, -0.500000, 0.809017],
    [0.147621, -0.716567, 0.681718],
    [0.000000, -0.525731, 0.850651],
    [0.425325, -0.688191, 0.587785],
    [0.587785, -0.425325, 0.688191],
    [0.688191, -0.587785, 0.425325],
    [-0.955423, 0.295242, 0.000000],
    [-0.951056, 0.162460, 0.262866],
    [-1.000000, 0.000000, 0.000000],
    [-0.850651, 0.000000, 0.525731],
    [-0.955423, -0.295242, 0.000000],
    [-0.951056, -0.162460, 0.262866],
    [-0.864188, 0.442863, -0.238856],
    [-0.951056, 0.162460, -0.262866],
    [-0.809017, 0.309017, -0.500000],
    [-0.864188, -0.442863, -0.238856],
    [-0.951056, -0.162460, -0.262866],
    [-0.809017, -0.309017, -0.500000],
    [-0.681718, 0.147621, -0.716567],
    [-0.681718, -0.147621, -0.716567],
    [-0.850651, 0.000000, -0.525731],
    [-0.688191, 0.587785, -0.425325],
    [-0.587785, 0.425325, -0.688191],
    [-0.425325, 0.688191, -0.587785],
    [-0.425325, -0.688191, -0.587785],
    [-0.587785, -0.425325, -0.688191],
    [-0.688191, -0.587785, -0.425325],
];

/// `ByteToDir`: the `bytedirs` unit normal of an 8-bit direction index (out of range ->
/// zero, like `q_math.c`).
#[must_use]
pub fn decode_byte_dir(dir_byte: i32) -> Vec3 {
    usize::try_from(dir_byte)
        .ok()
        .and_then(|i| BYTEDIRS.get(i))
        .map_or(Vec3::ZERO, |&v| Vec3::from_array(v))
}

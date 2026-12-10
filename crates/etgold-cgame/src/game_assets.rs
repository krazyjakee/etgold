//! Built-in game sounds and models (`gameSounds` / `gameModels` in `bg_public.h`,
//! `cgs.cachedSounds` / `cgs.cachedModels` in `cg_main.c`).
//!
//! ET:Legacy and No Quarter number a fixed list of sounds (No Quarter: models too) ahead of the
//! `CS_SOUNDS` / `CS_MODELS` configstrings. Their `G_SoundIndex` / `G_ModelIndex` return the
//! configstring slot plus `GAMESOUND_MAX` / `GAMEMODEL_MAX`, and `CG_GetGameSound` /
//! `CG_GetGameModel` serve every index below that from the client's own list. The lists differ
//! per mod and per release, so a networked sound or model index only means something next to
//! the server's [`GameDialect`]: read through the wrong list, every `loopSound`, sound event,
//! `modelindex` and `modelindex2` lands on a neighbouring configstring. Vanilla 2.60b and the
//! mods built on it index the configstrings directly.
//!
//! Inline BSP models (`SOLID_BMODEL` `modelindex`, `*N`) are engine indices and never go
//! through here.

use std::sync::{Arc, OnceLock};

use crate::profile::{GameDialect, GameProfile, WireLayout};

/// ET:Legacy `GAMESOUND_MAX`: `G_SoundIndex` offsets `CS_SOUNDS` indices by these cached sounds.
pub const LEGACY_GAMESOUND_MAX: usize = 14;

/// ET:Legacy `cgs.cachedSounds[gameSounds]` (`CG_RegisterSounds`); blank slots stay silent.
const LEGACY_SOUNDS: [&str; LEGACY_GAMESOUND_MAX] = [
    "",
    "sound/player/gurp1.wav",
    "sound/player/gurp2.wav",
    "sound/world/bubbles.wav",
    "sound/weapons/airstrike/airstrike_plane.wav",
    "",
    "",
    "",
    "sound/misc/vo_revive.wav",
    "sound/misc/referee.wav",
    "sound/misc/vote.wav",
    "sound/world/build.wav",
    "sound/world/chaircreak.wav",
    "sound/world/mg_constructed.wav",
];

/// No Quarter `cgs.cachedSounds[gameSounds]` (`CG_RegisterSounds`): the same 34 sounds in
/// 1.2.7, 1.2.8, 1.2.9, 1.3.0 and EoTS.
const NOQUARTER_SOUNDS: [&str; 34] = [
    "sound/player/gurp1.wav",
    "sound/player/gurp2.wav",
    "sound/weapons/airstrike/airstrike_plane.wav",
    "sound/weapons/artillery/artillery_fly_1.wav",
    "sound/weapons/artillery/artillery_fly_2.wav",
    "sound/weapons/artillery/artillery_fly_3.wav",
    "sound/world/jumppad.wav",
    "sound/world/build.wav",
    "sound/world/chaircreak.wav",
    "sound/movers/doors/default_door_locked.wav",
    "sound/misc/vo_resuscitate.wav",
    "sound/misc/vo_revive.wav",
    "sound/jetpilot/whack.wav",
    "sound/misc/windfly.wav",
    "sound/misc/referee.wav",
    "sound/misc/vote.wav",
    "sound/osp/banned.wav",
    "sound/osp/kicked.wav",
    "sound/spree/multikill.wav",
    "sound/spree/ultrakill.wav",
    "sound/spree/monsterkill.wav",
    "sound/spree/megakill.wav",
    "sound/spree/ludicrouskill.wav",
    "sound/spree/killingspree.wav",
    "sound/spree/rampage.wav",
    "sound/spree/dominating.wav",
    "sound/spree/unstoppable.wav",
    "sound/spree/godlike.wav",
    "sound/spree/wickedsick.wav",
    "sound/spree/potter.wav",
    "sound/spree/holyshit.wav",
    "sound/spree/humiliation.wav",
    "sound/spree/firstblood.wav",
    "sound/spree/firstheadshot.wav",
];

/// No Quarter 1.2.7 / 1.2.8 `cgs.cachedModels[gameModels]`.
const NOQUARTER_127_MODELS: [&str; 29] = [
    "models/multiplayer/flagpole/flagpole.md3",
    "models/mapobjects/light/searchlight_pivot.md3",
    "models/mapobjects/electronics/alarmbox.md3",
    "models/mapobjects/boxes/box32.md3",
    "models/mapobjects/boxes/box48.md3",
    "models/mapobjects/boxes/box64.md3",
    "models/furniture/bench/bench_sm.md3",
    "models/mapobjects/electronics/radio1.md3",
    "models/mapobjects/electronics/radios.md3",
    "models/furniture/bed/castlebed.md3",
    "models/furniture/table/56x112tablew.md3",
    "models/furniture/crate/crate32x64.md3",
    "models/furniture/table/woodflip.md3",
    "models/furniture/storage/lockertall.md3",
    "models/furniture/chair/chair_office3.md3",
    "models/furniture/chair/hiback5.md3",
    "models/furniture/chair/sidechair3.md3",
    "models/furniture/chair/chair_chat.md3",
    "models/furniture/chair/chair_chatarm.md3",
    "models/furniture/lights/desklamp.md3",
    "models/furniture/barrel/barrel_c.md3",
    "models/furniture/barrel/barrel_d.md3",
    "models/furniture/barrel/barrel_b.md3",
    "models/furniture/crate/crate64.md3",
    "models/furniture/crate/crate32.md3",
    "models/mapobjects/furniture/footlocker.md3",
    "models/ammo/rocket/rocket.md3",
    "models/multiplayer/mg42/mg42.md3",
    "models/mapobjects/weapons/mg42b.md3",
];

/// No Quarter 1.2.9 `cgs.cachedModels[gameModels]` (the dog tags joined at slot 1).
const NOQUARTER_129_MODELS: [&str; 30] = [
    "models/multiplayer/flagpole/flagpole.md3",
    "models/multiplayer/dogtags/dogtags.md3",
    "models/mapobjects/light/searchlight_pivot.md3",
    "models/mapobjects/electronics/alarmbox.md3",
    "models/mapobjects/boxes/box32.md3",
    "models/mapobjects/boxes/box48.md3",
    "models/mapobjects/boxes/box64.md3",
    "models/furniture/bench/bench_sm.md3",
    "models/mapobjects/electronics/radio1.md3",
    "models/mapobjects/electronics/radios.md3",
    "models/furniture/bed/castlebed.md3",
    "models/furniture/table/56x112tablew.md3",
    "models/furniture/crate/crate32x64.md3",
    "models/furniture/table/woodflip.md3",
    "models/furniture/storage/lockertall.md3",
    "models/furniture/chair/chair_office3.md3",
    "models/furniture/chair/hiback5.md3",
    "models/furniture/chair/sidechair3.md3",
    "models/furniture/chair/chair_chat.md3",
    "models/furniture/chair/chair_chatarm.md3",
    "models/furniture/lights/desklamp.md3",
    "models/furniture/barrel/barrel_c.md3",
    "models/furniture/barrel/barrel_d.md3",
    "models/furniture/barrel/barrel_b.md3",
    "models/furniture/crate/crate64.md3",
    "models/furniture/crate/crate32.md3",
    "models/mapobjects/furniture/footlocker.md3",
    "models/ammo/rocket/rocket.md3",
    "models/multiplayer/mg42/mg42.md3",
    "models/mapobjects/weapons/mg42b.md3",
];

/// No Quarter 1.3.0 / 1.3.1 / EoTS `cgs.cachedModels[gameModels]` (most props left the list).
const NOQUARTER_130_MODELS: [&str; 8] = [
    "models/multiplayer/flagpole/flagpole.md3",
    "models/multiplayer/dogtags/dogtags.md3",
    "models/furniture/chair/chair_office3.md3",
    "models/furniture/chair/hiback5.md3",
    "models/furniture/chair/sidechair3.md3",
    "models/ammo/rocket/rocket.md3",
    "models/multiplayer/mg42/mg42.md3",
    "models/mapobjects/weapons/mg42b.md3",
];

/// What a networked game sound or model index names ([`BuiltinAssets::sound_index`],
/// [`BuiltinAssets::model_index`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameAssetIndex {
    /// Slot of the client's own built-in list.
    Builtin(usize),
    /// Slot of the `CS_SOUNDS` / `CS_MODELS` configstring table.
    Configstring(usize),
}

type ArcPaths = OnceLock<Box<[Option<Arc<str>>]>>;

/// The sounds and models a game module numbers ahead of `CS_SOUNDS` / `CS_MODELS`.
#[derive(Debug)]
pub struct BuiltinAssets {
    sounds: &'static [&'static str],
    models: &'static [&'static str],
    sound_arcs: ArcPaths,
    model_arcs: ArcPaths,
}

static NONE: BuiltinAssets = BuiltinAssets::new(&[], &[]);
static LEGACY: BuiltinAssets = BuiltinAssets::new(&LEGACY_SOUNDS, &[]);
static NOQUARTER_127: BuiltinAssets = BuiltinAssets::new(&NOQUARTER_SOUNDS, &NOQUARTER_127_MODELS);
static NOQUARTER_129: BuiltinAssets = BuiltinAssets::new(&NOQUARTER_SOUNDS, &NOQUARTER_129_MODELS);
static NOQUARTER_130: BuiltinAssets = BuiltinAssets::new(&NOQUARTER_SOUNDS, &NOQUARTER_130_MODELS);

fn split(len: usize, index: i32) -> Option<GameAssetIndex> {
    let index = usize::try_from(index).ok()?;
    Some(match index.checked_sub(len) {
        Some(slot) => GameAssetIndex::Configstring(slot),
        None => GameAssetIndex::Builtin(index),
    })
}

fn path(list: &'static [&'static str], slot: usize) -> Option<&'static str> {
    list.get(slot).copied().filter(|p| !p.is_empty())
}

fn arc(cache: &ArcPaths, list: &'static [&'static str], slot: usize) -> Option<Arc<str>> {
    cache
        .get_or_init(|| {
            list.iter()
                .map(|p| (!p.is_empty()).then(|| Arc::from(*p)))
                .collect()
        })
        .get(slot)
        .cloned()
        .flatten()
}

impl BuiltinAssets {
    const fn new(sounds: &'static [&'static str], models: &'static [&'static str]) -> Self {
        Self {
            sounds,
            models,
            sound_arcs: OnceLock::new(),
            model_arcs: OnceLock::new(),
        }
    }

    /// No built-in assets: indices are `CS_SOUNDS` / `CS_MODELS` slots (vanilla 2.60b, ETPro,
    /// Jaymod, silEnT, N!tmod, ETJump).
    #[must_use]
    pub fn none() -> &'static Self {
        &NONE
    }

    /// The lists of the game module behind `dialect`.
    #[must_use]
    pub fn for_dialect(dialect: impl Into<GameDialect>) -> &'static Self {
        let dialect: GameDialect = dialect.into();
        match (dialect.game, dialect.layout) {
            (GameProfile::Legacy, _) => &LEGACY,
            (GameProfile::NoQuarter, WireLayout::NoQuarter127) => &NOQUARTER_127,
            (GameProfile::NoQuarter, WireLayout::NoQuarter130 | WireLayout::NoQuarter131) => {
                &NOQUARTER_130
            }
            (GameProfile::NoQuarter, _) => &NOQUARTER_129,
            _ => &NONE,
        }
    }

    /// Built-in sounds by `gameSounds` slot (`GAMESOUND_MAX` entries; blank slots are empty).
    #[must_use]
    pub const fn sounds(&self) -> &'static [&'static str] {
        self.sounds
    }

    /// Built-in models by `gameModels` slot (`GAMEMODEL_MAX` entries).
    #[must_use]
    pub const fn models(&self) -> &'static [&'static str] {
        self.models
    }

    /// Splits a networked sound index (`loopSound`, a sound event's `eventParm`, `dl_intensity`)
    /// into a built-in slot or a `CS_SOUNDS` slot; `None` for a negative index.
    #[must_use]
    pub fn sound_index(&self, index: i32) -> Option<GameAssetIndex> {
        split(self.sounds.len(), index)
    }

    /// Splits a networked model index (`modelindex` / `modelindex2` of a non-brush entity) into
    /// a built-in slot or a `CS_MODELS` slot; `None` for a negative index.
    #[must_use]
    pub fn model_index(&self, index: i32) -> Option<GameAssetIndex> {
        split(self.models.len(), index)
    }

    /// Path of built-in sound `slot`, unless it is blank or out of range.
    #[must_use]
    pub fn sound(&self, slot: usize) -> Option<&'static str> {
        path(self.sounds, slot)
    }

    /// [`Self::sound`] as a shared `Arc<str>` (allocated once per list).
    #[must_use]
    pub fn sound_arc(&self, slot: usize) -> Option<Arc<str>> {
        arc(&self.sound_arcs, self.sounds, slot)
    }

    /// Path of built-in model `slot`, unless it is out of range.
    #[must_use]
    pub fn model(&self, slot: usize) -> Option<&'static str> {
        path(self.models, slot)
    }

    /// [`Self::model`] as a shared `Arc<str>` (allocated once per list).
    #[must_use]
    pub fn model_arc(&self, slot: usize) -> Option<Arc<str>> {
        arc(&self.model_arcs, self.models, slot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vanilla_indices_are_configstring_slots() {
        for game in [
            GameProfile::Etmain,
            GameProfile::Etjump,
            GameProfile::Jaymod,
        ] {
            let assets = BuiltinAssets::for_dialect(game);
            assert_eq!(assets.sound_index(5), Some(GameAssetIndex::Configstring(5)));
            assert_eq!(assets.model_index(5), Some(GameAssetIndex::Configstring(5)));
            assert_eq!(assets.sound_index(-1), None);
        }
    }

    #[test]
    fn legacy_offsets_sounds_but_not_models() {
        let assets = BuiltinAssets::for_dialect(GameProfile::Legacy);
        assert_eq!(assets.sound_index(8), Some(GameAssetIndex::Builtin(8)));
        assert_eq!(assets.sound(8), Some("sound/misc/vo_revive.wav"));
        assert_eq!(assets.sound(0), None, "GAMESOUND_BLANK");
        assert_eq!(
            assets.sound_index(16),
            Some(GameAssetIndex::Configstring(2))
        );
        assert_eq!(assets.model_index(3), Some(GameAssetIndex::Configstring(3)));
    }

    #[test]
    fn noquarter_offsets_follow_the_release() {
        // `GAMESOUND_MAX` is 34 in every release; `GAMEMODEL_MAX` is 29, 30, then 8.
        for (layout, models) in [
            (WireLayout::NoQuarter127, 29),
            (WireLayout::Reference, 30),
            (WireLayout::NoQuarter130, 8),
            (WireLayout::NoQuarter131, 8),
        ] {
            let assets =
                BuiltinAssets::for_dialect(GameDialect::new(GameProfile::NoQuarter, layout));
            assert_eq!(assets.sounds().len(), 34, "{layout:?}");
            assert_eq!(assets.models().len(), models, "{layout:?}");
            // `G_SoundIndex` / `G_ModelIndex` of the first registered configstring.
            assert_eq!(
                assets.sound_index(35),
                Some(GameAssetIndex::Configstring(1))
            );
            assert_eq!(
                assets.model_index(models as i32 + 1),
                Some(GameAssetIndex::Configstring(1))
            );
            assert_eq!(
                assets.model(0),
                Some("models/multiplayer/flagpole/flagpole.md3")
            );
        }
        let nq129 = BuiltinAssets::for_dialect(GameProfile::NoQuarter);
        assert_eq!(nq129.sound(7), Some("sound/world/build.wav"));
        assert_eq!(
            nq129.model(1),
            Some("models/multiplayer/dogtags/dogtags.md3")
        );
        assert_eq!(nq129.model(28), Some("models/multiplayer/mg42/mg42.md3"));
        let nq127 = BuiltinAssets::for_dialect(GameDialect::new(
            GameProfile::NoQuarter,
            WireLayout::NoQuarter127,
        ));
        assert_eq!(nq127.model(27), Some("models/multiplayer/mg42/mg42.md3"));
        assert_eq!(
            nq129.sound_arc(11).as_deref(),
            Some("sound/misc/vo_revive.wav")
        );
        assert_eq!(nq129.sound_arc(34), None);
    }
}

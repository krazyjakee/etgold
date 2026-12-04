//! Model-based `LE_FRAGMENT` local entities: brass casings (`cgs.media.*BrassModel`), character
//! gibs (`<mesh>.gibs`, `CG_GibPlayer` / `CG_LaunchGib`) and the helmet knocked off by a headshot
//! (`EV_LOSE_HAT`, `CG_LoseHat`).
//!
//! Fragments spawn with a placeholder mesh (or none) plus a [`FragmentModel`]; once the model
//! loads from the VFS its frame-0 surfaces replace the placeholder. Flight, bounces and lifetime
//! are the shared `ShellCasingPhysics` / `WorldBounce` / `EphemeralVfx` simulation.

mod caches;
mod math;
mod systems;
#[cfg(test)]
mod tests;

pub use caches::{
    BrassModelCache, FragmentFade, FragmentModel, FragmentModelResolved, GibModelCache,
    LostHatRing, MAX_LOST_HATS, STOCK_GIB_MODELS,
};
pub use math::{
    ClientEventHistory, FRAGMENT_FADE_SECS, GIB_BLOOD_DOT_RADIUS, GIB_BLOOD_DOTS,
    GIB_HEAVY_DIRECT_SCALE, GIB_JUMP, GIB_JUNCTIONS, GIB_TAG_OFFSETS, GIB_VELOCITY,
    GORE_BLAST_MEMORY_MS, GORE_BLAST_MIN_DIST, GORE_BLAST_RADIUS, GORE_CHUNK_SCALE,
    GORE_DIRECTIONAL_SPEED, GORE_JUNCTION_CLOUD_SCALE, GORE_LAUNCH_SCALE, GORE_SCRAP_SCALE,
    GORE_SCRAPS_PER_CHUNK, GORE_SPLATTER_DIRECTIONAL_BIAS, GORE_SPLATTER_RAYS, GORE_SPLATTER_REACH,
    HAT_BOUNCE_FACTOR, LaunchedGib, LaunchedPosedGib, MAX_GIB_SPLATTER_DECALS_PER_FRAME,
    MAX_GIB_SPLATTER_DECALS_PER_GIB, MAX_GIB_SPLATTER_TRACES_PER_GIB, fallback_gib_tag_poses,
    for_each_client_event, for_each_client_event_in, gib_angular_velocity_bevy,
    gib_blood_dot_endpoints, gib_launch_velocity, gib_lifetime_secs_rand, gore_blast_dir,
    gore_directional_velocity, gore_push_dir, gore_splatter_endpoints, hat_model,
    launch_character_gibs, launch_posed_character_gibs, lose_hat_velocity, lost_hat_model,
    mouth_height, project_gib_blood_splatters,
};
pub use systems::{
    attach_fragment_models_system, spawn_lost_hats_system, spawn_player_gibs_system,
    tick_fragment_fade_system,
};

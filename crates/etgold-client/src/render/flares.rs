//! Flares and coronas: BSP flare surfaces (`MST_FLARE`, `r_flares`) and client-side
//! `corona` entities (`SP_corona`, `cg_coronas`, `cg_coronafardist`) drawn as additive,
//! screen-size-constant billboards with ET's occlusion-trace fade (`RB_TestFlare`,
//! `r_flareFade`, `r_flareSize`).

mod fade;
mod sources;
mod spawn;
#[cfg(test)]
mod tests;
mod update;

pub use fade::{
    FLARE_TEXTURE, FlareFade, FlareKind, FlareMaterials, FlareSource, flare_linear_color,
    set_corona_night_multiplier,
};
pub use spawn::{
    FlareBillboard, FlareFixtureAnchor, FlareFollowsParent, corona_billboard_bundle,
    spawn_map_flares_system,
};
pub use update::update_flares_system;

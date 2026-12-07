//! Client-side static `misc_gamemodel` entities (`SP_misc_gamemodel` / `CG_DrawMiscGamemodels`)
//! and `.md3` / `.mdc` LOD switching (`R_ComputeLOD`, `r_lodbias`, `r_lodscale`).

mod extract;
mod lod;
mod spawn;
#[cfg(test)]
mod tests;

#[cfg(test)]
use extract::{
    DEFAULT_MG42_MODEL, extract_offline_preview_beams_from_entities, misc_gamemodel_from_entity,
    offline_scripted_preview_from_entity,
};
pub use extract::{
    MiscGameModelSpawn, OfflineScriptedPreview, OfflineScriptedPreviewConfig,
    extract_misc_gamemodels,
};
pub use lod::{
    ModelLodSettings, ModelLods, sync_model_lod_settings_system, update_model_lods_system,
};
#[cfg(test)]
use spawn::et_model_transform;
pub use spawn::{MiscGameModel, OfflinePreviewParams, spawn_misc_gamemodels_system};

//! Per-frame runtime tick (`CG_DrawActiveFrame`): snapshot processing, prediction, events,
//! view and weapon state.

mod hud_sync;
mod predict_view;
mod snapshot_step;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::sync::Arc;

use etgold_physics::ClipMap;

use super::CGameRuntime;
use crate::engine_api::{CGameError, CGameFrameInput, CGameOutput};

#[cfg(test)]
pub(in crate::state) use predict_view::allow_free_look;
#[cfg(test)]
pub(in crate::state) use snapshot_step::sync_prediction_inputs;

/// Intern `path` into `cache`, returning a cloned `Arc<str>` with zero heap allocation on hits.
#[inline]
pub(super) fn intern_arc_str(cache: &mut HashSet<Arc<str>>, path: &str) -> Arc<str> {
    if let Some(existing) = cache.get(path) {
        Arc::clone(existing)
    } else {
        let arc: Arc<str> = Arc::from(path);
        cache.insert(Arc::clone(&arc));
        arc
    }
}

impl CGameRuntime {
    /// Execute a single `cgame` frame directly against a [`ClipMap`] without needing a trait
    /// object wrapper (ergonomic helper for `etgold-client` ECS systems and tests).
    pub fn tick_frame(
        &mut self,
        clipmap: &ClipMap,
        input: CGameFrameInput,
    ) -> Result<CGameOutput, CGameError> {
        let mut out = CGameOutput::new();
        self.tick_frame_into(clipmap, input, &mut out)?;
        Ok(out)
    }

    /// Execute a single `cgame` frame directly into an existing [`CGameOutput`] buffer, clearing
    /// it first so callers can reuse its `Vec` capacities across frames with zero heap churn.
    pub fn tick_frame_into(
        &mut self,
        clipmap: &ClipMap,
        input: CGameFrameInput,
        out: &mut CGameOutput,
    ) -> Result<(), CGameError> {
        out.clear();
        let step = self.step_snapshot_and_predict(clipmap, &input, out);
        self.dispatch_snapshot_events(&step, clipmap, out);
        self.update_predicted_view_and_camera(&step, clipmap, &input, out);
        self.sync_entities_lights_and_hud(step.interpolated, step.time, &input, out);
        Ok(())
    }
}

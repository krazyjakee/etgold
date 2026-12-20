//! Bevy 0.20 renderer for Native drivable multi-crew vehicles (`ET_VEHICLE`).
//!
//! Loads and articulates the original Wolfenstein: Enemy Territory vehicle `.md3` models directly
//! from the mounted VFS (`pak0.pk3`) with full Q3 shaders & PBR materials:
//! - **Battle Tank (`VehicleType::Tank`):**
//!   - Allies / Neutral: original temperate **Churchill Mk VII**
//!     (`models/mapobjects/tanks_sd/churchhill.md3` + `churchhill_turret.md3` +
//!     `churchhill_broken.md3`), mounted with `mg42nestbase.md3` / `mg42nest.md3` /
//!     `models/multiplayer/browning/thirdperson.md3`.
//!   - Axis: original desert **Churchill Mk VII**
//!     (`models/mapobjects/tanks_sd/churchhill_oasis.md3` + `churchhill_turret_oasis.md3` +
//!     `churchhill_broken_oasis.md3`), mounted with `mg42nestbase.md3` / `mg42nest.md3` /
//!     `models/mapobjects/tanks_sd/mg42.md3`.
//!   - Animates left & right tracks and cogwheels (`bits_forward`/`bits_backward`,
//!     `wheel_forward`/`wheel_backward`) from forward speed and neutral-steer hull rotation.
//! - **Transport Truck (`VehicleType::TransportTruck`):**
//!   - Original **Opel Blitz** (`models/mapobjects/blitz_sd/blitzbody.md3` +
//!     `blitzbody_damaged.MD3` + `blitzwheelsf.md3` + `blitzwheelsb.md3`) with front wheels split
//!     into independent steerable left/right hubs and spinning rear wheels.
//! - **Data-driven custom vehicles:** resolved from the active [`ClientVehicleDefs`] registry
//!   (`.md3`, `.glb` LOD0/LOD1/wreck, or proportional cuboid fallback) with `.etgfx` hooks.
//!
//! All coordinates arrive in native id Tech 3 Z-up (`glam::Vec3`) and are converted to Bevy Y-up
//! strictly at this boundary via [`crate::render::coords`].
//!
//! Motion: hulls are posed in `PostUpdate` after the cgame frame, from the same presentation pose
//! as the camera (sub-tick blended prediction for the local driver, velocity-smoothed interpolation
//! otherwise) plus a client-only cosmetic sprung body
//! ([`etgold_cgame::vehicles::VehicleSuspensionFx`]); seated crew are re-anchored onto the drawn
//! hull and truck wheels stay planted on the unsprung chassis.

mod articulation;
mod assets;
mod blitz_cab;
mod fx;
mod impact;
mod spawn;
#[cfg(test)]
mod tests;
mod wake;
mod wreck;

use bevy::prelude::*;

pub use articulation::{
    ResolvedVehicleRenderPaths, VEHICLE_LOD1_HYSTERESIS, VehicleArticulationTransforms,
    VehicleGlbLod, et_model_angles_to_bevy_quat, resolve_vehicle_render_paths,
    select_vehicle_glb_lod, vehicle_glb_path, vehicle_glb_path_for_def,
    vehicle_lod1_distance_for_tier, vehicle_part_transforms, vehicle_part_transforms_for_spec,
};
pub use assets::{ClientVehicleDefs, VehicleVisualAssets};
pub use fx::{
    VehicleFxScratch, VehicleFxState, etgfx_effect_name_candidates, vehicle_weapon_fx_system,
};
pub use spawn::{VehicleSyncScratch, VehicleVisualRoot, sync_vehicle_entities_system};
pub use wake::{
    BOAT_WAKE_SHADER_HANDLE, BOAT_WAKE_SHADER_SOURCE, BoatWakeMaterial, BoatWakeRibbon,
    BoatWakeState, BoatWakeUniform, register_boat_wake_shader, update_boat_wakes_system,
};
pub use wreck::{WreckFireLight, tick_wreck_fire_lights_system};

/// Bevy plugin wiring Native drivable vehicle rendering into `EtRenderPlugin`.
#[derive(Debug, Default, Clone, Copy)]
pub struct VehicleRenderPlugin;

impl Plugin for VehicleRenderPlugin {
    fn build(&self, app: &mut App) {
        wake::register_boat_wake_shader(app);
        if app.world().contains_resource::<AssetServer>()
            && !app.is_plugin_added::<MaterialPlugin<wake::BoatWakeMaterial>>()
        {
            app.add_plugins(MaterialPlugin::<wake::BoatWakeMaterial>::default());
        }
        app.init_resource::<ClientVehicleDefs>()
            .init_resource::<VehicleVisualAssets>()
            .init_resource::<wake::BoatWakeState>()
            .add_systems(
                Update,
                (
                    vehicle_weapon_fx_system.before(crate::vfx::particles::handle_spawn_vfx_events),
                    tick_wreck_fire_lights_system,
                ),
            )
            // Pose hulls from this frame's prediction (the cgame frame and the camera run in
            // `PostUpdate`), after live entities so seated crew can be re-anchored, and before
            // transforms propagate, so hull and camera never sit a frame apart. Boat wakes run
            // right after hulls are posed so bow waves and trails stay pixel-locked to the hull.
            .add_systems(
                PostUpdate,
                (
                    sync_vehicle_entities_system
                        .after(crate::bridge::net_loop::LiveFrameSet::Produce)
                        .after(crate::bridge::world::sync_live_entities_system)
                        .before(TransformSystems::Propagate),
                    wake::update_boat_wakes_system
                        .after(sync_vehicle_entities_system)
                        .before(TransformSystems::Propagate),
                ),
            );
    }
}

//! Background startup prewarming for stock characters and held weapons.

use std::sync::Arc;

use bevy::prelude::*;
use bevy::tasks::{AsyncComputeTaskPool, ComputeTaskPool, Task};

use super::MapLoadState;
use crate::render::bsp_loader::{LoadedMapAssets, MapVfsResource, vfs_content_signature};
use crate::render::characters::CharacterCache;
use crate::render::weapons::WeaponAssetCache;

/// Background startup prewarm for stock characters and held weapons so the first map load hits
/// warm CPU model caches instead of parsing every stock `.char`/`.mdm`/`.mdx`/`.weap`/`.md3` on
/// demand.
#[derive(Resource, Default)]
pub struct StartupModelPrewarmState {
    task: Option<Task<(CharacterCache, WeaponAssetCache)>>,
    last_vfs_sig: u64,
}

/// `Update`: once [`MapVfsResource`] mounts on the front-end menus, pre-parses stock characters
/// and weapons on [`AsyncComputeTaskPool`] and absorbs them into [`CharacterCache`] /
/// [`WeaponAssetCache`] when finished.
pub fn prewarm_stock_models_on_startup_system(
    vfs_res: Option<Res<MapVfsResource>>,
    map_load: Res<MapLoadState>,
    loaded_map: Res<LoadedMapAssets>,
    hw_profile: Option<Res<crate::hardware_profile::HardwareProfileState>>,
    mut state: ResMut<StartupModelPrewarmState>,
    mut characters: Option<ResMut<CharacterCache>>,
    mut weapons: Option<ResMut<WeaponAssetCache>>,
) {
    if let Some(task) = state.task.as_mut() {
        let Some((staged_chars, staged_weapons)) = bevy::tasks::futures::check_ready(task) else {
            return;
        };
        state.task = None;
        if let Some(cache) = characters.as_deref_mut() {
            cache.absorb_staged(staged_chars);
        }
        if let Some(cache) = weapons.as_deref_mut() {
            cache.absorb_staged(staged_weapons);
        }
        tracing::debug!("absorbed startup prewarmed stock character and weapon models");
        return;
    }
    if map_load.is_loading() || loaded_map.bsp.is_some() {
        return;
    }
    // Skip eager front-end parsing of all 30 stock characters and 63 weapons on Low/Software
    // tiers or <=4-thread CPUs so menu startup doesn't contend with disk & shader warmup.
    if hw_profile.as_deref().is_some_and(|hp| {
        matches!(
            hp.recommendation.tier,
            crate::hardware_profile::HardwareTier::Low
                | crate::hardware_profile::HardwareTier::Software
        ) || hp.snapshot.host.cpu_threads <= 4
    }) {
        return;
    }
    let Some(vfs_res) = vfs_res.as_deref() else {
        return;
    };
    let Some(pool) = AsyncComputeTaskPool::try_get() else {
        return;
    };
    let sig = vfs_content_signature(&vfs_res.vfs);
    if state.last_vfs_sig == sig {
        return;
    }
    state.last_vfs_sig = sig;
    let staged_chars = if let Some(cache) = characters.as_deref_mut() {
        cache.sync_vfs(&vfs_res.vfs);
        cache.staging_copy()
    } else {
        return;
    };
    let staged_weapons = if let Some(cache) = weapons.as_deref_mut() {
        cache.sync_vfs(&vfs_res.vfs);
        cache.staging_copy()
    } else {
        return;
    };
    let vfs = Arc::clone(&vfs_res.vfs);
    state.task = Some(pool.spawn(async move {
        let mut chars = staged_chars;
        let mut weaps = staged_weapons;
        if let Some(compute) = ComputeTaskPool::try_get().filter(|p| p.thread_num() > 1) {
            compute.scope(|scope| {
                scope.spawn(async {
                    chars.prewarm_stock(&vfs);
                });
                scope.spawn(async {
                    let _ = weaps.prewarm_stock(&vfs);
                });
            });
        } else {
            chars.prewarm_stock(&vfs);
            let _ = weaps.prewarm_stock(&vfs);
        }
        (chars, weaps)
    }));
}

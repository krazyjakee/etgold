//! ETGold Bevy 0.20 Wolfenstein: Enemy Territory client.

pub mod audio;
pub mod bridge;
pub mod input;
pub mod render;
pub mod ui;
pub mod vfx;

use bevy::audio::AudioPlugin as BevyDefaultAudioPlugin;
use bevy::prelude::*;
use tracing_subscriber::EnvFilter;

use crate::audio::EtAudioPlugin;
use crate::bridge::EtBridgePlugin;
use crate::input::EtInputPlugin;
use crate::render::{EtRenderPlugin, VisualPreset, spawn_freecam_camera};
use crate::ui::EtUiPlugin;
use crate::vfx::EtVfxPlugin;

fn main() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,wgpu=warn,naga=warn")),
        )
        .try_init();

    App::new()
        .add_plugins(
            DefaultPlugins
                .set(WindowPlugin {
                    primary_window: Some(Window {
                        title: "ETGold — Wolfenstein: Enemy Territory".to_string(),
                        ..default()
                    }),
                    ..default()
                })
                .disable::<BevyDefaultAudioPlugin>(),
        )
        .add_plugins((
            EtRenderPlugin::with_preset(VisualPreset::Enhanced),
            EtVfxPlugin,
            EtAudioPlugin,
            EtInputPlugin,
            EtUiPlugin,
            EtBridgePlugin,
        ))
        .add_systems(Startup, setup_initial_camera)
        .run();
}

fn setup_initial_camera(mut commands: Commands, settings: Res<crate::render::RenderSettings>) {
    spawn_freecam_camera(
        &mut commands,
        Transform::from_xyz(0.0, 64.0, 128.0).looking_at(Vec3::ZERO, Vec3::Y),
        &settings,
    );
}

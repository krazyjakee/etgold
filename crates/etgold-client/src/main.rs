//! ETGold Bevy 0.20 Wolfenstein: Enemy Territory client.

use bevy::prelude::*;

fn main() {
    App::new()
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: "ETGold — Wolfenstein: Enemy Territory".to_string(),
                ..default()
            }),
            ..default()
        }))
        .run();
}

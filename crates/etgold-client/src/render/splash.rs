//! Water splash rings for cgame `VfxKind::WaterSplash` (`EV_WATER_*` / bullet impacts on water):
//! a short-lived expanding, fading ring on the water surface.

use bevy::prelude::*;

/// Request a splash at `pos` (Bevy Y-up space).
#[derive(Message, Debug, Clone, Copy)]
pub struct WaterSplashEvent {
    /// Splash center.
    pub pos: Vec3,
    /// Water surface normal.
    pub normal: Vec3,
    /// Final ring radius (Quake units).
    pub radius: f32,
    /// Lifetime in seconds.
    pub duration_sec: f32,
    /// Linear RGBA tint.
    pub color: [f32; 4],
}

/// Active splash ring.
#[derive(Component, Debug, Clone)]
pub struct WaterSplash {
    age: f32,
    duration: f32,
    radius: f32,
    color: [f32; 4],
    material: Handle<StandardMaterial>,
}

/// Shared ring mesh.
#[derive(Resource, Default)]
pub struct WaterSplashAssets {
    ring: Option<Handle<Mesh>>,
}

/// Ring scale and alpha at normalized age `t` (`0..=1`): grows from 30 % to full radius while
/// fading out.
#[must_use]
pub fn splash_curve(t: f32, radius: f32, alpha: f32) -> (f32, f32) {
    let t = t.clamp(0.0, 1.0);
    (radius * (0.3 + 0.7 * t), alpha * (1.0 - t))
}

/// Spawns rings for [`WaterSplashEvent`]s.
pub fn spawn_water_splashes_system(
    mut commands: Commands,
    mut events: MessageReader<WaterSplashEvent>,
    mut assets: ResMut<WaterSplashAssets>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    for ev in events.read() {
        let ring = assets
            .ring
            .get_or_insert_with(|| meshes.add(Annulus::new(0.75, 1.0)))
            .clone();
        let [r, g, b, a] = ev.color;
        let material = materials.add(StandardMaterial {
            base_color: Color::srgba(r, g, b, a),
            alpha_mode: AlphaMode::Blend,
            unlit: true,
            cull_mode: None,
            double_sided: true,
            ..default()
        });
        let up = ev.normal.normalize_or(Vec3::Y);
        let (scale, _) = splash_curve(0.0, ev.radius.max(1.0), a);
        commands.spawn((
            Name::new("WaterSplash"),
            Mesh3d(ring),
            MeshMaterial3d(material.clone()),
            // The annulus lies in its XY plane; face it along the surface normal and lift it
            // slightly off the water to avoid z-fighting.
            Transform::from_translation(ev.pos + up * 0.5)
                .with_rotation(Quat::from_rotation_arc(Vec3::Z, up))
                .with_scale(Vec3::splat(scale)),
            bevy::light::NotShadowCaster,
            WaterSplash {
                age: 0.0,
                duration: ev.duration_sec.max(0.05),
                radius: ev.radius.max(1.0),
                color: ev.color,
                material,
            },
        ));
    }
}

/// Expands, fades and despawns splash rings.
pub fn animate_water_splashes_system(
    mut commands: Commands,
    time: Res<Time>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut splashes: Query<(Entity, &mut WaterSplash, &mut Transform)>,
) {
    let dt = time.delta_secs();
    for (entity, mut splash, mut transform) in &mut splashes {
        splash.age += dt;
        let t = splash.age / splash.duration;
        if t >= 1.0 {
            commands.entity(entity).despawn();
            continue;
        }
        let (scale, alpha) = splash_curve(t, splash.radius, splash.color[3]);
        transform.scale = Vec3::splat(scale);
        if let Some(mut material) = materials.get_mut(&splash.material) {
            let [r, g, b, _] = splash.color;
            material.base_color = Color::srgba(r, g, b, alpha);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splash_grows_and_fades() {
        let (s0, a0) = splash_curve(0.0, 20.0, 0.8);
        let (s1, a1) = splash_curve(1.0, 20.0, 0.8);
        assert!((s0 - 6.0).abs() < 1e-5 && (a0 - 0.8).abs() < 1e-5);
        assert!((s1 - 20.0).abs() < 1e-5 && a1.abs() < 1e-5);
        assert_eq!(splash_curve(2.0, 20.0, 0.8), splash_curve(1.0, 20.0, 0.8));
    }
}

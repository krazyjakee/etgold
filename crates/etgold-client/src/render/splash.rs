//! Water surface disturbances: the short-lived expanding ring of cgame `VfxKind::WaterSplash`
//! (bullet and blast impacts on water), and the spreading ripple trains and foam patch left
//! where a player's body broke the surface (`VfxKind::WaterEnter` / `WaterExit`).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;

use crate::render::bsp_loader::LoadedMapAssets;
use crate::vfx::particle_lighting::{LitParticleKind, compute_particle_light_tint};

/// Number of discrete alpha buckets cached for water splash materials (`0..=SPLASH_ALPHA_STEPS`).
const SPLASH_ALPHA_STEPS: u8 = 32;

/// Segments around the soft ripple / foam meshes.
const SOFT_MESH_SEGMENTS: u32 = 48;

/// `(radius, opacity)` loops of the ripple-train mesh: a strong leading crest at the rim trailed
/// by two weaker ones, each feathered to nothing on both sides. The mesh grows as a whole, so
/// the crests also drift apart as they travel outwards.
const RIPPLE_PROFILE: &[(f32, f32)] = &[
    (0.50, 0.0),
    (0.56, 0.22),
    (0.62, 0.0),
    (0.70, 0.0),
    (0.77, 0.5),
    (0.84, 0.0),
    (0.88, 0.0),
    (0.95, 1.0),
    (1.0, 0.0),
];

/// `(radius, opacity)` loops of the foam-patch mesh: densest in the middle, gone at the rim.
const FOAM_PROFILE: &[(f32, f32)] = &[(0.0, 1.0), (0.4, 0.85), (0.75, 0.35), (1.0, 0.0)];

/// How a splash is drawn on the water surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SplashStyle {
    /// One hard-edged expanding ring (bullet and blast impacts).
    #[default]
    Ring,
    /// Soft train of concentric ripples spreading from where a body broke the surface.
    Ripples,
    /// Soft patch of churned white water left where a body broke the surface.
    Foam,
}

/// 5-bit RGB quantization steps (`0..=31`, max 32 steps per channel) so similar splash tints share
/// cached materials (#372).
const SPLASH_RGB_STEPS: u8 = 31;

/// Material cache size above which unused entries (`Arc::strong_count <= 1`) are pruned (#372).
const SPLASH_MATERIAL_PRUNE_THRESHOLD: usize = 64;

/// Concurrent splash ring cap; spawning past it despawns the oldest ring (#215).
pub const MAX_WATER_SPLASHES: usize = 32;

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
    /// Shape drawn on the surface.
    pub style: SplashStyle,
    /// Seconds before it appears (staggers successive ripple trains).
    pub delay_sec: f32,
}

/// Active splash ring.
#[derive(Component, Debug, Clone)]
pub struct WaterSplash {
    /// Seconds since it appeared; negative while still waiting out its delay.
    age: f32,
    duration: f32,
    radius: f32,
    color: [f32; 4],
    style: SplashStyle,
    last_alpha_bucket: u8,
}

/// Shared splash meshes, quantized-alpha material cache, and the oldest-first live splash queue
/// enforcing [`MAX_WATER_SPLASHES`].
#[derive(Resource, Default)]
pub struct WaterSplashAssets {
    ring: Option<Handle<Mesh>>,
    ripples: Option<Handle<Mesh>>,
    foam: Option<Handle<Mesh>>,
    materials: HashMap<[u8; 4], Handle<StandardMaterial>>,
    live: VecDeque<Entity>,
}

/// Flat mesh in the `XY` plane (facing `+Z`, like [`Annulus`]) built from concentric loops at
/// the `(radius, opacity)` pairs of `profile`. The opacity rides in the vertex colour alpha, so
/// one shared material draws soft-edged bands.
fn radial_profile_mesh(profile: &[(f32, f32)], segments: u32) -> Mesh {
    let segments = segments.max(3);
    let per_loop = segments + 1;
    let vertex_count = profile.len() * per_loop as usize;
    let mut positions = Vec::with_capacity(vertex_count);
    let mut colors = Vec::with_capacity(vertex_count);
    let mut uvs = Vec::with_capacity(vertex_count);
    for &(radius, opacity) in profile {
        for seg in 0..per_loop {
            let angle = seg as f32 / segments as f32 * std::f32::consts::TAU;
            let (sin, cos) = angle.sin_cos();
            positions.push([radius * cos, radius * sin, 0.0]);
            colors.push([1.0, 1.0, 1.0, opacity]);
            uvs.push([0.5 + 0.5 * radius * cos, 0.5 - 0.5 * radius * sin]);
        }
    }
    let loops = u32::try_from(profile.len()).unwrap_or(1);
    let mut indices = Vec::with_capacity((loops.saturating_sub(1) * segments * 6) as usize);
    for ring in 0..loops.saturating_sub(1) {
        for seg in 0..segments {
            let inner = ring * per_loop + seg;
            let outer = inner + per_loop;
            indices.extend_from_slice(&[inner, outer, outer + 1, inner, outer + 1, inner + 1]);
        }
    }
    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, 0.0, 1.0]; vertex_count])
    .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uvs)
    .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, colors)
    .with_inserted_indices(Indices::U32(indices))
}

impl WaterSplashAssets {
    fn quantize_rgb(v: f32) -> u8 {
        let clamped = if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            1.0
        };
        (clamped * f32::from(SPLASH_RGB_STEPS)).round() as u8
    }

    fn quantize_alpha(alpha: f32) -> u8 {
        let clamped = if alpha.is_finite() {
            alpha.clamp(0.0, 1.0)
        } else {
            0.0
        };
        (clamped * f32::from(SPLASH_ALPHA_STEPS)).round() as u8
    }

    /// Drops cached splash materials no longer referenced by any live splash entity (#372).
    pub fn prune_unused_materials(&mut self) {
        self.materials.retain(|_, handle| match handle {
            Handle::Strong(arc) => Arc::strong_count(arc) > 1,
            Handle::Uuid(..) => true,
        });
    }

    /// Clears cached splash materials and live splash entity tracking on map unload (#372).
    pub fn clear(&mut self) {
        self.materials.clear();
        self.live.clear();
    }

    /// Shared mesh drawing `style` (built on first use).
    fn mesh_for(&mut self, meshes: &mut Assets<Mesh>, style: SplashStyle) -> Handle<Mesh> {
        let (slot, profile) = match style {
            SplashStyle::Ring => {
                return self
                    .ring
                    .get_or_insert_with(|| {
                        let mut mesh = Annulus::new(0.75, 1.0).mesh().build();
                        mesh.asset_usage = RenderAssetUsages::RENDER_WORLD;
                        meshes.add(mesh)
                    })
                    .clone();
            }
            SplashStyle::Ripples => (&mut self.ripples, RIPPLE_PROFILE),
            SplashStyle::Foam => (&mut self.foam, FOAM_PROFILE),
        };
        slot.get_or_insert_with(|| meshes.add(radial_profile_mesh(profile, SOFT_MESH_SEGMENTS)))
            .clone()
    }

    fn material_for(
        &mut self,
        materials: &mut Assets<StandardMaterial>,
        color: [f32; 4],
        alpha_bucket: u8,
    ) -> Handle<StandardMaterial> {
        let key = [
            Self::quantize_rgb(color[0]),
            Self::quantize_rgb(color[1]),
            Self::quantize_rgb(color[2]),
            alpha_bucket,
        ];
        if !self.materials.contains_key(&key)
            && self.materials.len() > SPLASH_MATERIAL_PRUNE_THRESHOLD
        {
            self.prune_unused_materials();
        }
        self.materials
            .entry(key)
            .or_insert_with(|| {
                let alpha = f32::from(alpha_bucket) / f32::from(SPLASH_ALPHA_STEPS);
                materials.add(StandardMaterial {
                    base_color: Color::linear_rgba(
                        f32::from(key[0]) / f32::from(SPLASH_RGB_STEPS),
                        f32::from(key[1]) / f32::from(SPLASH_RGB_STEPS),
                        f32::from(key[2]) / f32::from(SPLASH_RGB_STEPS),
                        alpha,
                    ),
                    alpha_mode: AlphaMode::Blend,
                    unlit: true,
                    cull_mode: None,
                    double_sided: true,
                    ..default()
                })
            })
            .clone()
    }
}

/// Ring scale and alpha at normalized age `t` (`0..=1`): grows from 30 % to full radius while
/// fading out.
#[must_use]
pub fn splash_curve(t: f32, radius: f32, alpha: f32) -> (f32, f32) {
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let radius = if radius.is_finite() {
        radius.max(0.0)
    } else {
        1.0
    };
    let alpha = if alpha.is_finite() {
        alpha.clamp(0.0, 1.0)
    } else {
        0.0
    };
    (radius * (0.3 + 0.7 * t), alpha * (1.0 - t))
}

/// Scale and alpha of a `style` splash at normalized age `t` (`0..=1`). Rings follow
/// [`splash_curve`]. Ripples and foam fade in over their first moments instead of popping, run
/// out fast and slow down as they spread, and thin away well before they stop: ripples start
/// near the body and reach their full radius, foam only swells a little around where it formed.
#[must_use]
pub fn splash_style_curve(style: SplashStyle, t: f32, radius: f32, alpha: f32) -> (f32, f32) {
    let (start, fade_power) = match style {
        SplashStyle::Ring => return splash_curve(t, radius, alpha),
        SplashStyle::Ripples => (0.15, 1.5),
        SplashStyle::Foam => (0.55, 2.0),
    };
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let radius = if radius.is_finite() {
        radius.max(0.0)
    } else {
        1.0
    };
    let alpha = if alpha.is_finite() {
        alpha.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let spread = 1.0 - (1.0 - t) * (1.0 - t);
    let fade_in = (t / 0.1).min(1.0);
    (
        radius * (start + (1.0 - start) * spread),
        alpha * fade_in * (1.0 - t).powf(fade_power),
    )
}

#[inline]
fn sanitize_unit(v: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        fallback
    }
}

/// Spawns rings for [`WaterSplashEvent`]s, keeping at most [`MAX_WATER_SPLASHES`] alive by
/// despawning the oldest ring first.
pub fn spawn_water_splashes_system(
    mut commands: Commands,
    mut events: MessageReader<WaterSplashEvent>,
    mut assets: ResMut<WaterSplashAssets>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    alive: Query<(), With<WaterSplash>>,
) {
    if events.is_empty() {
        return;
    }
    // Spawns from earlier runs are applied by now; drop rings that already faded out.
    assets.live.retain(|&e| alive.contains(e));
    let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
    for ev in events.read() {
        // Reject events with non-finite coordinates before creating transforms (#361).
        if !ev.pos.is_finite() {
            continue;
        }
        let ring = assets.mesh_for(&mut meshes, ev.style);
        let up = if ev.normal.is_finite() {
            ev.normal.normalize_or(Vec3::Y)
        } else {
            Vec3::Y
        };
        let radius = if ev.radius.is_finite() {
            ev.radius.clamp(1.0, 2048.0)
        } else {
            16.0
        };
        let duration = if ev.duration_sec.is_finite() {
            ev.duration_sec.clamp(0.05, 30.0)
        } else {
            0.5
        };
        let mut color = [
            sanitize_unit(ev.color[0], 1.0),
            sanitize_unit(ev.color[1], 1.0),
            sanitize_unit(ev.color[2], 1.0),
            sanitize_unit(ev.color[3], 0.0),
        ];
        // Ripples and foam are unlit like the ring, so take the local light level up front:
        // white water in a dark tunnel must not glow.
        if ev.style != SplashStyle::Ring {
            let light =
                compute_particle_light_tint(ev.pos, LitParticleKind::DustOrDebris, bsp, None, &[]);
            for (channel, gain) in color.iter_mut().zip(light.to_array()) {
                *channel *= gain.clamp(0.0, 1.0);
            }
        }
        let delay = if ev.delay_sec.is_finite() {
            ev.delay_sec.clamp(0.0, 10.0)
        } else {
            0.0
        };
        let (scale, alpha) = splash_style_curve(ev.style, 0.0, radius, color[3]);
        let alpha_bucket = WaterSplashAssets::quantize_alpha(alpha);
        let material = assets.material_for(&mut materials, color, alpha_bucket);
        let splash = commands
            .spawn((
                Name::new("WaterSplash"),
                Mesh3d(ring),
                MeshMaterial3d(material),
                // The mesh lies in its XY plane; face it along the surface normal and lift it
                // slightly off the water to avoid z-fighting.
                Transform::from_translation(ev.pos + up * 0.5)
                    .with_rotation(Quat::from_rotation_arc(Vec3::Z, up))
                    .with_scale(Vec3::splat(scale)),
                if delay > 0.0 {
                    Visibility::Hidden
                } else {
                    Visibility::Inherited
                },
                bevy::light::NotShadowCaster,
                bevy::light::NotShadowReceiver,
                WaterSplash {
                    age: -delay,
                    duration,
                    radius,
                    color,
                    style: ev.style,
                    last_alpha_bucket: alpha_bucket,
                },
            ))
            .id();
        if assets.live.len() >= MAX_WATER_SPLASHES
            && let Some(oldest) = assets.live.pop_front()
        {
            commands.entity(oldest).try_despawn();
        }
        assets.live.push_back(splash);
    }
}

/// Expands, fades and despawns splash rings using shared quantized-alpha materials.
pub fn animate_water_splashes_system(
    mut commands: Commands,
    time: Res<Time>,
    mut assets: ResMut<WaterSplashAssets>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut splashes: Query<(
        Entity,
        &mut WaterSplash,
        &mut Transform,
        &mut MeshMaterial3d<StandardMaterial>,
        &mut Visibility,
    )>,
) {
    let dt = time.delta_secs();
    for (entity, mut splash, mut transform, mut mat_handle, mut visibility) in &mut splashes {
        splash.age += dt;
        // Still waiting out its delay.
        if splash.age < 0.0 {
            continue;
        }
        visibility.set_if_neq(Visibility::Inherited);
        let t = splash.age / splash.duration;
        if t >= 1.0 {
            commands.entity(entity).try_despawn();
            continue;
        }
        let (scale, alpha) = splash_style_curve(splash.style, t, splash.radius, splash.color[3]);
        transform.scale = Vec3::splat(scale);
        let alpha_bucket = WaterSplashAssets::quantize_alpha(alpha);
        if alpha_bucket != splash.last_alpha_bucket {
            splash.last_alpha_bucket = alpha_bucket;
            mat_handle.0 = assets.material_for(&mut materials, splash.color, alpha_bucket);
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy::light::NotShadowReceiver;

    use super::*;

    #[test]
    fn splash_grows_and_fades() {
        let (s0, a0) = splash_curve(0.0, 20.0, 0.8);
        let (s1, a1) = splash_curve(1.0, 20.0, 0.8);
        assert!((s0 - 6.0).abs() < 1e-5 && (a0 - 0.8).abs() < 1e-5);
        assert!((s1 - 20.0).abs() < 1e-5 && a1.abs() < 1e-5);
        assert_eq!(splash_curve(2.0, 20.0, 0.8), splash_curve(1.0, 20.0, 0.8));
    }

    #[test]
    fn ripples_and_foam_fade_in_spread_and_die_out() {
        for style in [SplashStyle::Ripples, SplashStyle::Foam] {
            let (s0, a0) = splash_style_curve(style, 0.0, 40.0, 0.6);
            let (s_mid, a_mid) = splash_style_curve(style, 0.3, 40.0, 0.6);
            let (s1, a1) = splash_style_curve(style, 1.0, 40.0, 0.6);
            // Nothing pops in at full strength, and nothing is left at the end.
            assert!(a0.abs() < 1e-5 && a1.abs() < 1e-5, "{style:?}");
            assert!(a_mid > 0.1 && a_mid < 0.6, "{style:?}");
            assert!(s0 < s_mid && s_mid < s1, "{style:?}");
            assert!((s1 - 40.0).abs() < 1e-4, "{style:?}");
            // Most of the spreading happens early.
            assert!(s_mid - s0 > (s1 - s0) * 0.45, "{style:?}");
            let (s_nan, a_nan) = splash_style_curve(style, f32::NAN, f32::NAN, f32::NAN);
            assert!(s_nan.is_finite() && a_nan.is_finite());
        }
        // Ripples run out from the body; foam stays close to where it formed.
        let ripples = splash_style_curve(SplashStyle::Ripples, 0.0, 40.0, 0.6).0;
        let foam = splash_style_curve(SplashStyle::Foam, 0.0, 40.0, 0.6).0;
        assert!(ripples < foam);
        assert_eq!(
            splash_style_curve(SplashStyle::Ring, 0.4, 20.0, 0.8),
            splash_curve(0.4, 20.0, 0.8)
        );
    }

    #[test]
    fn soft_meshes_feather_every_band_to_nothing() {
        let segments = SOFT_MESH_SEGMENTS;
        for profile in [RIPPLE_PROFILE, FOAM_PROFILE] {
            // The rim is always transparent, so the mesh never ends in a hard edge.
            assert_eq!(profile.last().map(|p| p.1), Some(0.0));
            assert!(profile.windows(2).all(|w| w[0].0 < w[1].0));
            let mesh = radial_profile_mesh(profile, segments);
            let vertices = profile.len() * (segments as usize + 1);
            assert_eq!(mesh.count_vertices(), vertices);
            assert!(mesh.attribute(Mesh::ATTRIBUTE_COLOR).is_some());
            let Some(Indices::U32(indices)) = mesh.indices() else {
                panic!("u32 indices");
            };
            assert_eq!(indices.len(), (profile.len() - 1) * segments as usize * 6);
            assert!(indices.iter().all(|&i| (i as usize) < vertices));
        }
    }

    #[test]
    fn delayed_splashes_stay_hidden_until_their_turn() {
        let mut app = App::new();
        app.init_resource::<WaterSplashAssets>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Time>()
            .add_message::<WaterSplashEvent>()
            .add_systems(
                Update,
                (spawn_water_splashes_system, animate_water_splashes_system).chain(),
            );
        let event = |delay_sec| WaterSplashEvent {
            pos: Vec3::ZERO,
            normal: Vec3::Y,
            radius: 30.0,
            duration_sec: 2.0,
            color: [0.9, 0.95, 1.0, 0.5],
            style: SplashStyle::Ripples,
            delay_sec,
        };
        {
            let mut msgs = app.world_mut().resource_mut::<Messages<WaterSplashEvent>>();
            msgs.write(event(0.0));
            msgs.write(event(0.25));
        }
        let visible = |app: &mut App| {
            let mut q = app.world_mut().query::<(&WaterSplash, &Visibility)>();
            let mut rows: Vec<_> = q
                .iter(app.world())
                .map(|(s, v)| (s.age, *v == Visibility::Hidden))
                .collect();
            rows.sort_by(|a, b| a.0.total_cmp(&b.0));
            rows
        };
        app.update();
        app.update();
        let rows = visible(&mut app);
        assert_eq!(rows.len(), 2);
        // The delayed train is still waiting (negative age, hidden); the first already shows.
        assert!(rows[0].0 < 0.0 && rows[0].1);
        assert!(rows[1].0 >= 0.0 && !rows[1].1);

        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_millis(300));
        app.update();
        let rows = visible(&mut app);
        assert!(rows.iter().all(|&(age, hidden)| age >= 0.0 && !hidden));
    }

    #[test]
    fn water_splashes_are_capped_and_oldest_evicted() {
        let mut app = App::new();
        app.init_resource::<WaterSplashAssets>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .add_message::<WaterSplashEvent>()
            .add_systems(Update, spawn_water_splashes_system);

        let total = MAX_WATER_SPLASHES + 20;
        for frame in 0..2 {
            {
                let mut msgs = app.world_mut().resource_mut::<Messages<WaterSplashEvent>>();
                for i in 0..total / 2 {
                    msgs.write(WaterSplashEvent {
                        pos: Vec3::new((frame * (total / 2) + i) as f32, 0.0, 0.0),
                        normal: Vec3::Y,
                        radius: 16.0,
                        duration_sec: 5.0,
                        color: [0.8, 0.9, 1.0, 0.7],
                        style: SplashStyle::Ring,
                        delay_sec: 0.0,
                    });
                }
            }
            app.update();
        }

        let mut q = app
            .world_mut()
            .query_filtered::<(&Transform, Has<NotShadowReceiver>), With<WaterSplash>>();
        let rows: Vec<(f32, bool)> = q
            .iter(app.world())
            .map(|(tf, no_shadow)| (tf.translation.x, no_shadow))
            .collect();
        assert_eq!(rows.len(), MAX_WATER_SPLASHES);
        assert!(rows.iter().all(|&(_, no_shadow)| no_shadow));
        let oldest_kept = rows.iter().map(|&(x, _)| x).fold(f32::INFINITY, f32::min);
        assert_eq!(oldest_kept, (total - MAX_WATER_SPLASHES) as f32);

        // Ring mesh is GPU-only (RENDER_WORLD) and cached material uses linear RGBA (#372).
        let assets = app.world().resource::<WaterSplashAssets>();
        let ring_handle = assets.ring.as_ref().expect("ring mesh");
        let ring = app
            .world()
            .resource::<Assets<Mesh>>()
            .get(ring_handle)
            .unwrap();
        assert_eq!(ring.asset_usage, RenderAssetUsages::RENDER_WORLD);
        let mat_handle = assets.materials.values().next().expect("cached material");
        let mat = app
            .world()
            .resource::<Assets<StandardMaterial>>()
            .get(mat_handle)
            .unwrap();
        assert!(matches!(mat.base_color, Color::LinearRgba(_)));
    }

    #[test]
    fn splash_materials_quantize_prune_clear_and_reject_non_finite_events() {
        let mut app = App::new();
        app.init_resource::<WaterSplashAssets>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .add_message::<WaterSplashEvent>()
            .add_systems(Update, spawn_water_splashes_system);

        // Non-finite position is skipped; non-finite radius/duration/color are sanitized (#361).
        {
            let mut msgs = app.world_mut().resource_mut::<Messages<WaterSplashEvent>>();
            msgs.write(WaterSplashEvent {
                pos: Vec3::new(f32::NAN, 0.0, 0.0),
                normal: Vec3::Y,
                radius: 16.0,
                duration_sec: 1.0,
                color: [0.5, 0.5, 0.5, 0.8],
                style: SplashStyle::Ring,
                delay_sec: 0.0,
            });
            msgs.write(WaterSplashEvent {
                pos: Vec3::new(10.0, 20.0, 30.0),
                normal: Vec3::NAN,
                radius: f32::INFINITY,
                duration_sec: f32::NAN,
                color: [f32::NAN, f32::NEG_INFINITY, 0.5, 0.8],
                style: SplashStyle::Ripples,
                delay_sec: f32::NAN,
            });
        }
        app.update();
        let mut q = app.world_mut().query::<(&Transform, &WaterSplash)>();
        let spawned: Vec<_> = q.iter(app.world()).collect();
        assert_eq!(spawned.len(), 1);
        assert!(spawned[0].0.translation.is_finite() && spawned[0].0.scale.is_finite());
        assert!(spawned[0].1.duration.is_finite() && spawned[0].1.radius.is_finite());

        // Populate > SPLASH_MATERIAL_PRUNE_THRESHOLD unreferenced entries and verify pruning + clear.
        let mut assets = WaterSplashAssets::default();
        let mut mats = Assets::<StandardMaterial>::default();
        for i in 0..80_u32 {
            let r = (i % 32) as f32 / 31.0;
            let g = ((i / 32) % 32) as f32 / 31.0;
            let _ = assets.material_for(&mut mats, [r, g, 0.5, 1.0], 8);
        }
        assert!(assets.materials.len() <= SPLASH_MATERIAL_PRUNE_THRESHOLD + 1);
        assets.clear();
        assert!(assets.materials.is_empty());
        assert!(assets.live.is_empty());
    }
}

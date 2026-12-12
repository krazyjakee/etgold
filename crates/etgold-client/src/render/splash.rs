//! Water surface disturbances: the short-lived expanding ring of cgame `VfxKind::WaterSplash`
//! (bullet and blast impacts on water), and the spreading ripple trains and foam patch left
//! where a player's body broke the surface (`VfxKind::WaterEnter` / `WaterExit`).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use bevy::asset::{RenderAssetUsages, uuid_handle};
use bevy::ecs::system::SystemParam;
use bevy::mesh::MeshVertexBufferLayoutRef;
use bevy::pbr::{MaterialPipeline, MaterialPipelineKey};
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, RenderPipelineDescriptor, ShaderType, SpecializedMeshPipelineError,
};
use bevy::shader::ShaderRef;

mod meshes;
#[cfg(test)]
mod tests;

use meshes::{
    CROWN_RINGS, CROWN_SEGMENTS, FOAM_PROFILE, RIPPLE_PROFILE, SOFT_MESH_SEGMENTS,
    crown_scale_curve, map_water_body_tint, radial_profile_mesh, sanitize_unit,
    shoreline_safe_radius, splash_crown_mesh, splash_disc_mesh, splash_style_curve,
};

use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::fog::{GlobalFogState, MapCollision, global_fog_alpha};
use crate::render::multiview::MultiviewCamera;
use crate::render::presets::RenderSettings;
use crate::render::sky::SkyPortalCamera;
use crate::render::visual_lab::{
    CachedEffectiveVisualLab, VisualLabConfig, VisualLabRuntimeAssets,
};
use crate::vfx::particle_lighting::{LitParticleKind, compute_particle_light_tint};

/// Stable handle of the embedded `water_splash.wgsl` shader.
pub const WATER_SPLASH_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001401");

/// Embedded WESL source for [`WaterSplashMaterial`].
pub const WATER_SPLASH_SHADER_SOURCE: &str = include_str!("../../assets/shaders/water_splash.wgsl");

/// Number of discrete alpha buckets cached for water splash materials (`0..=SPLASH_ALPHA_STEPS`).
const SPLASH_ALPHA_STEPS: u8 = 32;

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
/// cached materials.
const SPLASH_RGB_STEPS: u8 = 31;

/// Material cache size above which unused entries (`Arc::strong_count <= 1`) are pruned.
const SPLASH_MATERIAL_PRUNE_THRESHOLD: usize = 64;

/// Concurrent splash ring cap; spawning past it despawns the oldest ring.
const MAX_WATER_SPLASHES: usize = 96;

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

/// Active splash ring, ripple train, foam boil, or 3D liquid crown.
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

/// Shader rendering mode for [`EnhancedWaterSplash`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnhancedSplashKind {
    /// Dispersive specular concentric wave ripples (`style = 0`).
    Ripples,
    /// Organic lacy churning whitewater foam (`style = 1`).
    Foam,
    /// Short-lived 3D flaring translucent liquid splash crown (`style = 2`).
    Crown,
}

impl EnhancedSplashKind {
    const fn shader_code(self) -> f32 {
        match self {
            Self::Ripples => 0.0,
            Self::Foam => 1.0,
            Self::Crown => 2.0,
        }
    }
}

/// Extra animation metadata for shader-driven `ET Gold` splashes ([`WaterSplashMaterial`]).
#[derive(Component, Debug, Clone, Copy)]
pub struct EnhancedWaterSplash {
    kind: EnhancedSplashKind,
    /// Peak crown height in Quake units (used when `kind == EnhancedSplashKind::Crown`).
    crown_height: f32,
}

/// GPU uniform uploaded by [`WaterSplashMaterial`] (`water_splash.wgsl`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect, ShaderType)]
pub struct WaterSplashUniform {
    /// `x` = normalized age `t` (`0..1`), `y` = shader style code (`0`/`1`/`2`),
    /// `z` = deterministic per-splash seed, `w` = base opacity (`0..1`).
    pub params: Vec4,
    /// `rgb` = locally lit foam/highlight tint (linear), `a` = final world radius (Quake units).
    pub color: Vec4,
    /// `rgb` = linear map water body tint, `a` = sun specular strength (`0..1`).
    pub water_tint: Vec4,
    /// `xyz` = normalized Bevy sun direction (toward sun), `w` = global fog opacity (`0..1`).
    pub sun_dir: Vec4,
    /// `rgb` = linear global fog colour.
    pub fog_color: Vec4,
}

/// Custom shader-driven water splash material (`r_expWaterSplashes`, graduated into `ET Gold`).
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
pub struct WaterSplashMaterial {
    #[uniform(0)]
    pub params: WaterSplashUniform,
}

impl Material for WaterSplashMaterial {
    fn fragment_shader() -> ShaderRef {
        WATER_SPLASH_SHADER_HANDLE.into()
    }

    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Blend
    }

    fn enable_prepass() -> bool {
        false
    }

    fn enable_shadows() -> bool {
        false
    }

    fn specialize(
        _pipeline: &MaterialPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        _layout: &MeshVertexBufferLayoutRef,
        _key: MaterialPipelineKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        descriptor.primitive.cull_mode = None;
        Ok(())
    }
}

/// Shared splash meshes, quantized-alpha material cache, and the oldest-first live splash queue
/// enforcing [`MAX_WATER_SPLASHES`].
#[derive(Resource, Default)]
pub struct WaterSplashAssets {
    ring: Option<Handle<Mesh>>,
    ripples: Option<Handle<Mesh>>,
    foam: Option<Handle<Mesh>>,
    disc: Option<Handle<Mesh>>,
    crown: Option<Handle<Mesh>>,
    materials: HashMap<[u8; 4], Handle<StandardMaterial>>,
    live: VecDeque<Entity>,
    seed_seq: u32,
}

impl WaterSplashAssets {
    fn quantize_rgb(v: f32) -> u8 {
        (sanitize_unit(v, 1.0) * f32::from(SPLASH_RGB_STEPS)).round() as u8
    }

    fn quantize_alpha(alpha: f32) -> u8 {
        (sanitize_unit(alpha, 0.0) * f32::from(SPLASH_ALPHA_STEPS)).round() as u8
    }

    /// Drops cached splash materials no longer referenced by any live splash entity.
    fn prune_unused_materials(&mut self) {
        self.materials.retain(|_, handle| match handle {
            Handle::Strong(arc) => Arc::strong_count(arc) > 1,
            Handle::Uuid(..) => true,
        });
    }

    /// Clears cached splash materials and live splash entity tracking on map unload.
    pub fn clear(&mut self) {
        self.materials.clear();
        self.live.clear();
    }

    /// Shared circular disc mesh for shader-driven ripples and foam.
    fn disc_mesh(&mut self, meshes: &mut Assets<Mesh>) -> Handle<Mesh> {
        self.disc
            .get_or_insert_with(|| meshes.add(splash_disc_mesh(SOFT_MESH_SEGMENTS)))
            .clone()
    }

    /// Shared 3D flaring crown mesh for shader-driven splash crowns.
    fn crown_mesh(&mut self, meshes: &mut Assets<Mesh>) -> Handle<Mesh> {
        self.crown
            .get_or_insert_with(|| meshes.add(splash_crown_mesh(CROWN_SEGMENTS, CROWN_RINGS)))
            .clone()
    }

    #[allow(clippy::approx_constant)]
    fn next_seed(&mut self) -> f32 {
        self.seed_seq = self.seed_seq.wrapping_add(1);
        (self.seed_seq as f32 * 1.618_034) % 97.0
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

/// Read-only scene and Visual Lab context used by [`spawn_water_splashes_system`].
#[derive(SystemParam)]
pub struct SplashSceneContext<'w> {
    loaded_map: Option<Res<'w, LoadedMapAssets>>,
    collision: Option<Res<'w, MapCollision>>,
    fog: Option<Res<'w, GlobalFogState>>,
    vl_config: Option<Res<'w, VisualLabConfig>>,
    vl_cached: Option<Res<'w, CachedEffectiveVisualLab>>,
    vl_runtime: Option<Res<'w, VisualLabRuntimeAssets>>,
    settings: Option<Res<'w, RenderSettings>>,
}

/// Spawns rings for [`WaterSplashEvent`]s, keeping at most [`MAX_WATER_SPLASHES`] alive by
/// despawning the oldest ring first.
///
/// Under `VisualPreset::EtGold` with `r_expWaterSplashes 1` (and when [`WaterSplashMaterial`]
/// storage is present), spawns shader-driven dispersive ripples, lacy whitewater foam, and a
/// companion 3D liquid crown skirt. Under `Classic`, per-map opt-out, or minimal unit-test apps,
/// falls back cleanly to the stock quantized [`StandardMaterial`] path.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn spawn_water_splashes_system(
    mut commands: Commands,
    mut events: MessageReader<WaterSplashEvent>,
    mut assets: ResMut<WaterSplashAssets>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut water_materials: Option<ResMut<Assets<WaterSplashMaterial>>>,
    ctx: SplashSceneContext<'_>,
    cameras: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    alive: Query<(), With<WaterSplash>>,
) {
    if events.is_empty() {
        return;
    }
    // Spawns from earlier runs are applied by now; drop rings that already faded out.
    assets.live.retain(|&e| alive.contains(e));
    let bsp = ctx.loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
    let enhanced = water_materials.is_some()
        && ctx
            .vl_config
            .as_deref()
            .zip(ctx.settings.as_deref())
            .is_some_and(|(cfg, rs)| {
                let eff = ctx.loaded_map.as_deref().map_or_else(
                    || cfg.effective(rs.preset, None),
                    |lm| CachedEffectiveVisualLab::resolve(ctx.vl_cached.as_deref(), cfg, rs, lm),
                );
                eff.water_splashes
            });
    let water_body = map_water_body_tint(ctx.fog.as_deref());
    let (sun_dir, sun_strength) =
        ctx.vl_runtime
            .as_deref()
            .map_or((Vec3::new(0.35, 0.85, 0.35).normalize(), 0.55), |rt| {
                let dir = rt.sun_dir_bevy.normalize_or(Vec3::Y);
                let strength = if !rt.has_sun {
                    0.25
                } else if rt.sun_is_moon {
                    0.35
                } else {
                    0.85
                };
                (dir, strength)
            });
    let cam_pose = cameras.iter().next().copied();
    let active_fog = ctx
        .fog
        .as_deref()
        .and_then(|f| f.server.or(f.global_override).or(f.map));
    let fog_linear = active_fog.map_or(Vec3::ZERO, |spec| {
        let lin = Color::srgb(
            spec.color.x.clamp(0.0, 1.0),
            spec.color.y.clamp(0.0, 1.0),
            spec.color.z.clamp(0.0, 1.0),
        )
        .to_linear();
        Vec3::new(lin.red, lin.green, lin.blue)
    });
    let clip = ctx.collision.as_deref().and_then(|c| c.clip.as_deref());

    for ev in events.read() {
        // Reject events with non-finite coordinates before creating transforms.
        if !ev.pos.is_finite() {
            continue;
        }
        let up = if ev.normal.is_finite() {
            ev.normal.normalize_or(Vec3::Y)
        } else {
            Vec3::Y
        };
        let mut radius = if ev.radius.is_finite() {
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
        if ev.style != SplashStyle::Ring || enhanced {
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

        if enhanced && let Some(water_mats) = water_materials.as_deref_mut() {
            if let Some(clip) = clip {
                radius = shoreline_safe_radius(clip, ev.pos, radius);
            }
            let fog_alpha = match (active_fog, cam_pose) {
                (Some(spec), Some(cam)) => {
                    let forward_z = (ev.pos - cam.translation()).dot(*cam.forward()).max(0.0);
                    global_fog_alpha(&spec, forward_z)
                }
                _ => 0.0,
            };
            let kind = match ev.style {
                SplashStyle::Foam => EnhancedSplashKind::Foam,
                SplashStyle::Ripples | SplashStyle::Ring => EnhancedSplashKind::Ripples,
            };
            let disc = assets.disc_mesh(&mut meshes);
            let seed = assets.next_seed();
            let base_alpha = (color[3]
                * if kind == EnhancedSplashKind::Foam {
                    1.35
                } else {
                    1.25
                })
            .clamp(0.0, 1.0);
            let (scale, _) = splash_style_curve(ev.style, 0.0, radius, base_alpha);
            let mat = water_mats.add(WaterSplashMaterial {
                params: WaterSplashUniform {
                    params: Vec4::new(0.0, kind.shader_code(), seed, base_alpha),
                    color: Vec4::new(color[0], color[1], color[2], radius),
                    water_tint: water_body.extend(sun_strength),
                    sun_dir: sun_dir.extend(fog_alpha),
                    fog_color: fog_linear.extend(1.0),
                },
            });
            let splash = commands
                .spawn((
                    Name::new("WaterSplash"),
                    Mesh3d(disc),
                    MeshMaterial3d(mat),
                    Transform::from_translation(ev.pos + up * 0.55)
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
                        last_alpha_bucket: 0,
                    },
                    EnhancedWaterSplash {
                        kind,
                        crown_height: 0.0,
                    },
                ))
                .id();
            if assets.live.len() >= MAX_WATER_SPLASHES
                && let Some(oldest) = assets.live.pop_front()
            {
                commands.entity(oldest).try_despawn();
            }
            assets.live.push_back(splash);

            // Companion 3D translucent liquid splash crown on impact (one per Foam event).
            if ev.style == SplashStyle::Foam && delay <= 0.0 {
                let crown_mesh = assets.crown_mesh(&mut meshes);
                let crown_seed = assets.next_seed();
                let crown_radius = (radius * 0.72).clamp(5.5, 44.0);
                let crown_height = (radius * 0.92).clamp(7.5, 58.0);
                let crown_duration = (0.28 + radius * 0.0045).clamp(0.28, 0.56);
                let crown_alpha = (color[3] * 1.45).clamp(0.28, 0.85);
                let (xy, z) = crown_scale_curve(0.0, crown_radius, crown_height);
                let crown_mat = water_mats.add(WaterSplashMaterial {
                    params: WaterSplashUniform {
                        params: Vec4::new(
                            0.0,
                            EnhancedSplashKind::Crown.shader_code(),
                            crown_seed,
                            crown_alpha,
                        ),
                        color: Vec4::new(color[0], color[1], color[2], crown_radius),
                        water_tint: water_body.extend(sun_strength),
                        sun_dir: sun_dir.extend(fog_alpha),
                        fog_color: fog_linear.extend(1.0),
                    },
                });
                let crown = commands
                    .spawn((
                        Name::new("WaterSplashCrown"),
                        Mesh3d(crown_mesh),
                        MeshMaterial3d(crown_mat),
                        Transform::from_translation(ev.pos + up * 0.25)
                            .with_rotation(Quat::from_rotation_arc(Vec3::Z, up))
                            .with_scale(Vec3::new(xy, xy, z)),
                        Visibility::Inherited,
                        bevy::light::NotShadowCaster,
                        bevy::light::NotShadowReceiver,
                        WaterSplash {
                            age: 0.0,
                            duration: crown_duration,
                            radius: crown_radius,
                            color,
                            style: SplashStyle::Foam,
                            last_alpha_bucket: 0,
                        },
                        EnhancedWaterSplash {
                            kind: EnhancedSplashKind::Crown,
                            crown_height,
                        },
                    ))
                    .id();
                if assets.live.len() >= MAX_WATER_SPLASHES
                    && let Some(oldest) = assets.live.pop_front()
                {
                    commands.entity(oldest).try_despawn();
                }
                assets.live.push_back(crown);
            }
            continue;
        }

        let ring = assets.mesh_for(&mut meshes, ev.style);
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

/// Expands, fades and despawns both classic quantized-alpha splashes and shader-driven `ET Gold`
/// splashes (ripples, lacy foam, and 3D liquid crowns).
#[allow(clippy::type_complexity)]
pub fn animate_water_splashes_system(
    mut commands: Commands,
    time: Res<Time>,
    mut assets: ResMut<WaterSplashAssets>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut water_materials: Option<ResMut<Assets<WaterSplashMaterial>>>,
    mut splashes: Query<(
        Entity,
        &mut WaterSplash,
        &mut Transform,
        Option<&mut MeshMaterial3d<StandardMaterial>>,
        Option<&MeshMaterial3d<WaterSplashMaterial>>,
        Option<&EnhancedWaterSplash>,
        &mut Visibility,
    )>,
) {
    let dt = time.delta_secs();
    for (entity, mut splash, mut transform, std_mat, water_mat, enhanced, mut visibility) in
        &mut splashes
    {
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
        if let (Some(enhanced), Some(water_mat), Some(water_mats)) =
            (enhanced, water_mat, water_materials.as_deref_mut())
        {
            match enhanced.kind {
                EnhancedSplashKind::Crown => {
                    let (xy, z) = crown_scale_curve(t, splash.radius, enhanced.crown_height);
                    transform.scale = Vec3::new(xy, xy, z);
                }
                EnhancedSplashKind::Ripples | EnhancedSplashKind::Foam => {
                    let (scale, _) =
                        splash_style_curve(splash.style, t, splash.radius, splash.color[3]);
                    transform.scale = Vec3::splat(scale);
                }
            }
            if let Some(mut mat) = water_mats.get_mut(&water_mat.0) {
                mat.params.params.x = t.clamp(0.0, 1.0);
            }
            continue;
        }
        if let Some(mut mat_handle) = std_mat {
            let (scale, alpha) =
                splash_style_curve(splash.style, t, splash.radius, splash.color[3]);
            transform.scale = Vec3::splat(scale);
            let alpha_bucket = WaterSplashAssets::quantize_alpha(alpha);
            if alpha_bucket != splash.last_alpha_bucket {
                splash.last_alpha_bucket = alpha_bucket;
                mat_handle.0 = assets.material_for(&mut materials, splash.color, alpha_bucket);
            }
        }
    }
}

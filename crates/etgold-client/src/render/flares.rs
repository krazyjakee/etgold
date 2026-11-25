//! Flares and coronas (#66): BSP flare surfaces (`MST_FLARE`, `r_flares`) and client-side
//! `corona` entities (`SP_corona`, `cg_coronas`, `cg_coronafardist`) drawn as additive,
//! screen-size-constant billboards with ET's occlusion-trace fade (`RB_TestFlare`,
//! `r_flareFade`, `r_flareSize`).

use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use etgold_bsp::{BspEntity, BspMap, FaceType};
use etgold_physics::MASK_SOLID;

use super::bsp_loader::{LoadedMapAssets, MapVfsResource, PvsCluster, TextureCache};
use super::coords::{bevy_to_et_pos, et_to_bevy_pos};
use super::fog::MapCollision;
use super::image_quality::{RenderCvarState, TextureLoadFlags};
use super::lighting::MapEntity;
use super::sky::SkyPortalCamera;
use crate::vfx::smoke::{ActiveSmokePlume, smoke_occludes_sightline};

/// Stock flare image (`flareShader` in `_unsorted.shader`).
pub const FLARE_TEXTURE: &str = "gfx/misc/flare5";

/// Kind of flare source.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FlareKind {
    /// Client-side `corona` entity (`cg_coronas`).
    Corona,
    /// BSP flare surface (`r_flares`) facing `normal` (intensity fades as it turns away).
    Surface {
        /// Surface normal (ET Z-up).
        normal: Vec3,
    },
}

/// A static flare / corona source of the loaded map.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlareSource {
    /// Origin in ET Z-up space.
    pub origin: Vec3,
    /// Colour (`0..1`).
    pub color: Vec3,
    /// Size scale (`scale` key).
    pub scale: f32,
    /// Source kind.
    pub kind: FlareKind,
}

/// ET `SP_corona` colour: `_color` / `color` keys, transmitted as 8-bit channels (values above
/// 1.0 wrap); white when neither key is present.
#[must_use]
pub fn corona_color(ent: &BspEntity) -> Vec3 {
    let Some(c) = ent.get_vec3("_color").or_else(|| ent.get_vec3("color")) else {
        return Vec3::ONE;
    };
    let wrap = |v: f32| (((v * 255.0) as i32) & 0xFF) as f32 / 255.0;
    Vec3::new(wrap(c.x), wrap(c.y), wrap(c.z))
}

/// Extracts client-side coronas (`SP_corona`: entities with a `targetname`, `scriptname` or
/// `spawnflags` are server-side and skipped) and BSP flare surfaces.
#[must_use]
pub fn extract_flare_sources(bsp: &BspMap) -> Vec<FlareSource> {
    let mut out = Vec::new();
    for ent in &bsp.entities {
        if !ent
            .classname()
            .is_some_and(|c| c.eq_ignore_ascii_case("corona"))
        {
            continue;
        }
        if ent.get("targetname").is_some()
            || ent.get("scriptname").is_some()
            || ent.get("spawnflags").is_some()
        {
            continue;
        }
        let origin = ent.origin().unwrap_or(Vec3::ZERO);
        // `scale` is networked as a 10-bit integer of `scale * 255`.
        let scale = ent.get_f32("scale").unwrap_or(1.0);
        let scale = (((scale * 255.0) as i32) & 0x3FF) as f32 / 255.0;
        out.push(FlareSource {
            origin,
            color: corona_color(ent),
            scale,
            kind: FlareKind::Corona,
        });
    }
    for face in &bsp.faces {
        if face.face_type != FaceType::Flare {
            continue;
        }
        // ET `ParseFlare`: origin = lightmapOrigin, colour = lightmapVecs[0], normal = [2].
        out.push(FlareSource {
            origin: face.lightmap_origin,
            color: face.lightmap_vecs[0].clamp(Vec3::ZERO, Vec3::ONE),
            scale: 1.0,
            kind: FlareKind::Surface {
                normal: face.lightmap_vecs[2].normalize_or_zero(),
            },
        });
    }
    out
}

/// ET `RB_TestFlare` fade state.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FlareFade {
    /// Result of the last occlusion test.
    pub visible: bool,
    /// Current draw intensity in `[0, 1]`.
    pub intensity: f32,
}

impl FlareFade {
    /// Advances the fade by `dt` seconds: intensity ramps towards `1` while visible and
    /// towards `0` while occluded at `rate` per second (`r_flareFade`).
    pub fn step(&mut self, visible: bool, dt: f32, rate: f32) {
        self.visible = visible;
        let delta = dt.max(0.0) * rate.max(0.0);
        self.intensity = if visible {
            (self.intensity + delta).min(1.0)
        } else {
            (self.intensity - delta).max(0.0)
        };
    }

    /// ET drops flares that were not added this frame (off-screen / too far): the next time
    /// they appear they fade in from zero.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// World-space half size of a flare billboard at view depth `depth` that reproduces ET's
/// screen-space size `viewportWidth * (r_flareSize * scale / 640 + 8 / depth)`.
#[must_use]
pub fn flare_world_half_size(depth: f32, flare_size: f32, scale: f32, fov_x: f32) -> f32 {
    let tan_half = (fov_x * 0.5).tan().max(1e-3);
    2.0 * tan_half * (flare_size * scale / 640.0 * depth.max(0.0) + 8.0)
}

/// Whether a flare at `to_flare` (from the eye, ET space) is inside the view cone of
/// `forward` with horizontal FOV `fov_x` (ET `CG_Corona` "behind" test).
#[must_use]
pub fn flare_in_view_cone(to_flare: Vec3, forward: Vec3, fov_x: f32) -> bool {
    let d = to_flare.normalize_or_zero();
    d.dot(forward) > (fov_x * 0.5).cos()
}

/// Billboard of one [`FlareSource`].
#[derive(Component, Debug, Clone)]
pub struct FlareBillboard {
    /// Source.
    pub source: FlareSource,
    /// Fade state.
    pub fade: FlareFade,
    /// Own material (colour × intensity).
    pub material: Handle<StandardMaterial>,
    /// Intensity last written into the material.
    pub applied: f32,
}

fn procedural_flare_image() -> Image {
    const SIZE: u32 = 64;
    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = (x as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let dy = (y as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let v = (1.0 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0).powi(2);
            let b = (v * 255.0) as u8;
            data.extend_from_slice(&[b, b, b, 255]);
        }
    }
    Image::new(
        Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    )
}

/// Spawns flare billboards when a new BSP is loaded.
#[allow(clippy::too_many_arguments)]
pub fn spawn_map_flares_system(
    mut commands: Commands,
    loaded_map: Res<LoadedMapAssets>,
    vfs_res: Option<Res<MapVfsResource>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut texture_cache: ResMut<TextureCache>,
    mut last_bsp: Local<Option<usize>>,
) {
    if !loaded_map.is_changed() {
        return;
    }
    let Some(bsp) = loaded_map.bsp.as_ref() else {
        return;
    };
    let ptr = Arc::as_ptr(bsp) as usize;
    if *last_bsp == Some(ptr) {
        return;
    }
    *last_bsp = Some(ptr);

    let sources = extract_flare_sources(bsp);
    if sources.is_empty() {
        return;
    }
    let flags = TextureLoadFlags {
        allow_picmip: false,
        mipmaps: true,
    };
    let texture = vfs_res
        .as_ref()
        .and_then(|res| {
            texture_cache.load_diffuse_if_present(&res.vfs, &mut images, FLARE_TEXTURE, true, flags)
        })
        .unwrap_or_else(|| images.add(procedural_flare_image()));
    let quad = meshes.add(Rectangle::new(2.0, 2.0));

    for source in &sources {
        let cluster = bsp.point_cluster(source.origin);
        let material = materials.add(StandardMaterial {
            base_color: Color::LinearRgba(LinearRgba::new(
                source.color.x,
                source.color.y,
                source.color.z,
                0.0,
            )),
            base_color_texture: Some(texture.clone()),
            unlit: true,
            alpha_mode: AlphaMode::Add,
            fog_enabled: false,
            double_sided: true,
            cull_mode: None,
            ..default()
        });
        commands.spawn((
            Name::new("Flare"),
            MapEntity,
            PvsCluster::single(cluster),
            FlareBillboard {
                source: *source,
                fade: FlareFade::default(),
                material: material.clone(),
                applied: 0.0,
            },
            Mesh3d(quad.clone()),
            MeshMaterial3d(material),
            Transform::from_translation(et_to_bevy_pos(source.origin)),
            Visibility::Hidden,
            NotShadowCaster,
            NotShadowReceiver,
        ));
    }
    tracing::info!(flares = sources.len(), "spawned flares / coronas");
}

/// Per-frame occlusion test, fade and billboard placement of flares.
///
/// `PostUpdate`, after `TransformSystems::Propagate` and before visibility propagation (#214):
/// reads the propagated main-camera pose of this frame.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_flares_system(
    time: Res<Time>,
    cvars: Res<RenderCvarState>,
    collision: Res<MapCollision>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    cameras: Query<
        (&GlobalTransform, &Projection),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    smoke_plumes: Query<&ActiveSmokePlume>,
    mut flares: Query<
        (
            &mut FlareBillboard,
            &mut Transform,
            Option<&mut GlobalTransform>,
            &mut Visibility,
            Option<&PvsCluster>,
        ),
        Without<Camera3d>,
    >,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut plumes: Local<Vec<ActiveSmokePlume>>,
) {
    if flares.is_empty() {
        return;
    }
    let Some((cam, projection)) = cameras.iter().next() else {
        return;
    };
    let (fov_y, aspect) = match projection {
        Projection::Perspective(p) => (p.fov, p.aspect_ratio),
        _ => (std::f32::consts::FRAC_PI_2, 1.0),
    };
    let fov_x = 2.0 * ((fov_y * 0.5).tan() * aspect.max(0.1)).atan();
    let eye_bevy = cam.translation();
    let eye = bevy_to_et_pos(eye_bevy);
    let forward = bevy_to_et_pos(eye_bevy + *cam.forward()) - eye;
    let dt = time.delta_secs();
    let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
    let cam_cluster = bsp.map_or(-1, |b| b.point_cluster(eye));
    plumes.clear();
    plumes.extend(smoke_plumes.iter().copied());

    for (mut flare, mut transform, global, mut visibility, pvs) in &mut flares {
        let source = flare.source;
        let enabled = match source.kind {
            FlareKind::Corona => cvars.coronas > 0,
            FlareKind::Surface { .. } => cvars.flares,
        };
        let to_flare = source.origin - eye;
        let dist = to_flare.length();
        let trace_all = cvars.coronas == 2 && source.kind == FlareKind::Corona;
        let in_cone = flare_in_view_cone(to_flare, forward, fov_x);
        let too_far = matches!(source.kind, FlareKind::Corona) && dist > cvars.corona_far_dist;
        let pvs_visible = match (bsp, pvs) {
            (Some(b), Some(c)) => c.is_visible_from(b, cam_cluster),
            _ => true,
        };

        if !enabled || (!trace_all && (!in_cone || too_far || !pvs_visible)) {
            flare.fade.reset();
        } else {
            let world_visible = collision.clip.as_ref().is_none_or(|clip| {
                clip.box_trace(eye, source.origin, Vec3::ZERO, Vec3::ZERO, 0, MASK_SOLID)
                    .fraction
                    >= 1.0
            });
            let flare_bevy = et_to_bevy_pos(source.origin);
            let smoke_occluded = smoke_occludes_sightline(&plumes, eye_bevy, flare_bevy);
            flare
                .fade
                .step(world_visible && !smoke_occluded, dt, cvars.flare_fade);
        }

        let mut intensity = flare.fade.intensity;
        if let FlareKind::Surface { normal } = source.kind {
            intensity *= (-to_flare.normalize_or_zero()).dot(normal).max(0.0);
        }
        let target_vis = if intensity > 1e-3 {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
        visibility.set_if_neq(target_vis);
        if (intensity - flare.applied).abs() > 1e-3 {
            flare.applied = intensity;
            if let Some(mut mat) = materials.get_mut(&flare.material) {
                mat.base_color = Color::LinearRgba(LinearRgba::new(
                    source.color.x,
                    source.color.y,
                    source.color.z,
                    intensity,
                ));
            }
        }
        if target_vis == Visibility::Hidden {
            continue;
        }

        // Screen-aligned billboard, pulled slightly towards the eye so the lamp geometry it
        // sits in does not clip it (visibility is decided by the trace, as in ET).
        let depth = to_flare.dot(forward.normalize_or_zero()).max(1.0);
        let half = flare_world_half_size(depth, cvars.flare_size, source.scale, fov_x);
        let pull = (dist * 0.5).min(16.0);
        let pos = source.origin - to_flare.normalize_or_zero() * pull;
        transform.translation = et_to_bevy_pos(pos);
        transform.rotation = cam.rotation();
        transform.scale = Vec3::splat(half);
        // Runs after transform propagation (#214): flares are root entities, so mirror the
        // billboard into its `GlobalTransform` for this frame's culling and draw.
        if let Some(mut global) = global {
            *global = GlobalTransform::from(*transform);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flare_fades_out_when_occluded_and_back_in() {
        let mut fade = FlareFade::default();
        // r_flareFade 7: fully visible after 1/7 s.
        for _ in 0..10 {
            fade.step(true, 1.0 / 60.0, 7.0);
        }
        assert!(fade.visible);
        assert!((fade.intensity - 1.0).abs() < 1e-6);

        // Acceptance (#66): corona sprites fade out when occluded (not pop).
        fade.step(false, 1.0 / 60.0, 7.0);
        assert!(fade.intensity > 0.8 && fade.intensity < 1.0);
        for _ in 0..9 {
            fade.step(false, 1.0 / 60.0, 7.0);
        }
        assert_eq!(fade.intensity, 0.0);
        assert!(!fade.visible);

        fade.step(true, 0.05, 7.0);
        assert!((fade.intensity - 0.35).abs() < 1e-5);
        fade.reset();
        assert_eq!(fade, FlareFade::default());
    }

    #[test]
    fn flare_size_is_screen_constant_and_cone_test_matches_cg_corona() {
        let fov = 90.0_f32.to_radians();
        let near = flare_world_half_size(100.0, 40.0, 1.0, fov);
        let far = flare_world_half_size(1000.0, 40.0, 1.0, fov);
        // Linear in depth (constant screen size) plus ET's 8 px / depth term.
        assert!((near - 2.0 * (6.25 + 8.0)).abs() < 1e-3);
        assert!((far - 2.0 * (62.5 + 8.0)).abs() < 1e-2);

        assert!(flare_in_view_cone(
            Vec3::new(100.0, 10.0, 0.0),
            Vec3::X,
            fov
        ));
        assert!(!flare_in_view_cone(
            Vec3::new(-100.0, 0.0, 0.0),
            Vec3::X,
            fov
        ));
        assert!(!flare_in_view_cone(
            Vec3::new(10.0, 100.0, 0.0),
            Vec3::X,
            fov
        ));
    }

    #[test]
    fn coronas_and_flare_surfaces_are_extracted() {
        let ents = etgold_bsp::parse_entities(
            "{\n\"classname\" \"corona\"\n\"origin\" \"10 20 30\"\n\"_color\" \"1 0.5 0\"\n\"scale\" \"2\"\n}\n\
             {\n\"classname\" \"corona\"\n\"origin\" \"0 0 0\"\n\"targetname\" \"lamp\"\n}\n\
             {\n\"classname\" \"corona\"\n\"origin\" \"5 5 5\"\n}\n",
        )
        .expect("entities");
        let colors: Vec<Vec3> = ents.iter().map(corona_color).collect();
        assert!((colors[0] - Vec3::new(1.0, 128.0 / 255.0, 0.0)).length() < 0.01);
        assert_eq!(colors[2], Vec3::ONE);
    }

    #[test]
    fn active_smoke_plume_occludes_flares_and_fades_them_out() {
        use std::time::Duration;

        use crate::vfx::{COVERT_SMOKE_CORE_OPACITY, SmokeKind};

        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<RenderCvarState>()
            .init_resource::<MapCollision>()
            .init_resource::<Assets<StandardMaterial>>()
            .add_systems(Update, update_flares_system);

        let mat = app
            .world_mut()
            .resource_mut::<Assets<StandardMaterial>>()
            .add(StandardMaterial::default());

        // Camera at origin looking down -Z (ET +Y = (0, 1, 0), Bevy -Z = (0, 0, -1)).
        app.world_mut().spawn((
            Camera3d::default(),
            GlobalTransform::from(Transform::from_translation(Vec3::ZERO)),
            Projection::Perspective(PerspectiveProjection::default()),
        ));

        // Corona directly ahead at ET (0, 400, 0) -> Bevy (0, 0, -400).
        let flare_entity = app
            .world_mut()
            .spawn((
                FlareBillboard {
                    source: FlareSource {
                        origin: Vec3::new(0.0, 400.0, 0.0),
                        color: Vec3::ONE,
                        scale: 1.0,
                        kind: FlareKind::Corona,
                    },
                    fade: FlareFade {
                        visible: true,
                        intensity: 1.0,
                    },
                    material: mat,
                    applied: 1.0,
                },
                Transform::default(),
                Visibility::Inherited,
            ))
            .id();

        // Spawn a Covert Ops smoke plume right on the sightline at Bevy (0, 0, -200).
        let smoke_entity = app
            .world_mut()
            .spawn(ActiveSmokePlume {
                kind: SmokeKind::CovertSmoke,
                center: Vec3::new(0.0, 0.0, -200.0),
                occlusion_radius: 100.0,
                core_opacity: COVERT_SMOKE_CORE_OPACITY,
                elapsed_sec: 4.0,
                duration_sec: 15.0,
            })
            .id();

        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_secs_f32(0.5));
        app.update();

        let flare = app
            .world()
            .get::<FlareBillboard>(flare_entity)
            .expect("flare");
        assert!(!flare.fade.visible, "smoke must occlude flare sightline");
        assert_eq!(flare.fade.intensity, 0.0);
        assert_eq!(
            *app.world().get::<Visibility>(flare_entity).expect("vis"),
            Visibility::Hidden
        );

        // Removing the smoke plume lets the flare fade back in.
        app.world_mut().despawn(smoke_entity);
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_secs_f32(0.5));
        app.update();

        let flare = app
            .world()
            .get::<FlareBillboard>(flare_entity)
            .expect("flare");
        assert!(flare.fade.visible);
        assert!(flare.fade.intensity > 0.5);
    }
}

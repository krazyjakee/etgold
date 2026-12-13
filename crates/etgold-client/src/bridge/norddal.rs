//! Presentation of the native Norddal scene. Brush motion and timing come from the server.
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy_hanabi::{EffectProperties, EffectSpawner, ParticleEffect, SpawnerSettings};

use super::ClientGameSession;
use crate::render::bsp_loader::{InlineBrushModel, LoadedMapAssets};
use crate::render::coords::et_to_bevy_pos;
use crate::vfx::particles::VfxEffectPresets;
use crate::vfx::sorted_smoke::SortedSmokeEmitter;
use crate::vfx::sprites::VfxSpriteTextures;
use crate::vfx::{SceneWeatherOverride, WeatherKind};

const CS_SCENE: u16 = 922;

pub(super) fn scenario_active(state: &etgold_cgame::CGameState) -> bool {
    let slot = i32::from(CS_SCENE - etgold_cgame::objectives::CS_STRINGS);
    state.match_info.map_name == "norddal"
        && state
            .cs_strings
            .get(&slot)
            .is_some_and(|scene| scene.starts_with("norddal "))
}

#[derive(Default)]
pub(super) struct Scene {
    train_model: Option<usize>,
    span_model: Option<usize>,
    package: Option<Entity>,
    train: Option<Entity>,
    yard: Option<Entity>,
    gear: RunningGear,
    fire: Option<Entity>,
    slide: Option<Entity>,
    office: Option<Entity>,
    collapse: Option<Entity>,
    storm: bool,
}

// Wheel centres are in the same local frame as railway.py. Roll from the
// rendered position so a blocked train, a late join and a restart all agree.
#[derive(Default)]
struct RunningGear {
    hubs: Vec<(Entity, Vec3, f32)>,
    rods: Vec<(Entity, f32)>,
    last_x: Option<f32>,
}

impl RunningGear {
    fn spawn(
        &mut self,
        cmd: &mut Commands,
        train: Entity,
        meshes: &mut Assets<Mesh>,
        materials: &mut Assets<StandardMaterial>,
    ) {
        let mut paint = |rgb: [f32; 3]| {
            materials.add(StandardMaterial {
                base_color: Color::srgb_from_array(rgb),
                metallic: 0.24,
                perceptual_roughness: 0.48,
                ..default()
            })
        };
        let iron = paint([0.28, 0.25, 0.24]);
        let steel = paint([0.66, 0.65, 0.61]);
        let black = paint([0.088, 0.081, 0.074]);
        let crank = paint([0.49, 0.17, 0.10]);
        let cube = meshes.add(Cuboid::default());
        let disc = meshes.add(Cylinder::new(1., 1.).mesh().resolution(28).build());
        let side = Quat::from_rotation_x(std::f32::consts::FRAC_PI_2);
        let mut part = |parent,
                        mesh: &Handle<Mesh>,
                        mat: &Handle<StandardMaterial>,
                        offset,
                        size,
                        rotation| {
            cmd.spawn((
                ChildOf(parent),
                Mesh3d(mesh.clone()),
                MeshMaterial3d(mat.clone()),
                Transform::from_translation(offset)
                    .with_scale(size)
                    .with_rotation(rotation),
            ))
            .id()
        };
        // Pilot, four coupled driving axles and two two-axle tender bogies.
        for (x, r) in [
            (72., 20.),
            (180., 28.),
            (245., 28.),
            (310., 28.),
            (375., 28.),
            (510., 20.),
            (570., 20.),
            (657., 20.),
            (717., 20.),
        ] {
            for sign in [-1., 1.] {
                let centre = Vec3::new(x, r + 6., sign * 25.);
                let hub = part(train, &disc, &steel, centre, Vec3::new(r, 7., r), side);
                self.hubs.push((hub, centre, r));
                let outer = |d| Vec3::Y * (sign * d);
                // Children of the scaled disc are in unit-radius hub coordinates.
                part(
                    hub,
                    &disc,
                    &black,
                    outer(0.48),
                    Vec3::new(0.91, 0.12, 0.91),
                    Quat::IDENTITY,
                );
                for i in 0..7 {
                    part(
                        hub,
                        &cube,
                        &iron,
                        outer(0.6),
                        Vec3::new(1.84, 0.16, 0.092),
                        Quat::from_rotation_y(i as f32 * std::f32::consts::PI / 7.),
                    );
                }
                part(
                    hub,
                    &disc,
                    &steel,
                    outer(0.7),
                    Vec3::new(0.2, 0.24, 0.2),
                    Quat::IDENTITY,
                );
                if r == 28. {
                    part(
                        hub,
                        &disc,
                        &crank,
                        outer(0.82) + Vec3::X * 0.5,
                        Vec3::new(0.18, 0.5, 0.18),
                        Quat::IDENTITY,
                    );
                }
            }
        }
        for sign in [-1., 1.] {
            let rod = part(
                train,
                &cube,
                &steel,
                Vec3::ZERO,
                Vec3::new(202., 4., 3.),
                Quat::IDENTITY,
            );
            self.rods.push((rod, sign));
        }
    }

    fn roll(&mut self, cmd: &mut Commands, x: f32) {
        if self.last_x.replace(x) == Some(x) {
            return;
        }
        let phase = |sign: f32, r: f32| {
            (7040. - x) / r
                + if sign > 0. {
                    0.
                } else {
                    std::f32::consts::FRAC_PI_2
                }
        };
        for &(hub, centre, r) in &self.hubs {
            let rotation = Quat::from_rotation_z(phase(centre.z, r))
                * Quat::from_rotation_x(std::f32::consts::FRAC_PI_2);
            cmd.entity(hub).insert(
                Transform::from_translation(centre)
                    .with_rotation(rotation)
                    .with_scale(Vec3::new(r, 7., r)),
            );
        }
        for &(rod, sign) in &self.rods {
            let (sin, cos) = phase(sign, 28.).sin_cos();
            cmd.entity(rod).insert(
                Transform::from_xyz(277.5 + 14. * cos, 34. + 14. * sin, sign * 34.)
                    .with_scale(Vec3::new(202., 4., 3.)),
            );
        }
    }
}

fn group(commands: &mut Commands, pos: Vec3) -> Entity {
    commands
        .spawn((Transform::from_translation(pos), Visibility::Inherited))
        .id()
}

fn lamp(commands: &mut Commands, parent: Entity, offset: Vec3, intensity: f32, range: f32) {
    commands.spawn((
        ChildOf(parent),
        Transform::from_translation(offset),
        PointLight {
            color: Color::srgb(1., 0.56, 0.23),
            intensity,
            radius: 12.,
            affects_lightmapped_mesh_diffuse: true,
            range,
            shadow_maps_enabled: false,
            ..default()
        },
    ));
}

fn mist(commands: &mut Commands, parent: Entity, offset: Vec3, size: f32, drift: Vec3) {
    commands.spawn((
        ChildOf(parent),
        Transform::from_translation(offset),
        Visibility::Inherited,
        SortedSmokeEmitter::smoke_column(10., Vec4::new(0.79, 0.85, 0.95, 0.64), size, drift, 2.6),
    ));
}

fn toggle(
    commands: &mut Commands,
    id: &mut Option<Entity>,
    active: bool,
    pos: Vec3,
    spawn: impl FnOnce(&mut Commands, Entity),
) {
    if active && id.is_none() {
        let parent = group(commands, pos);
        spawn(commands, parent);
        *id = Some(parent);
    } else if !active && let Some(old) = id.take() {
        commands.entity(old).try_despawn();
    }
}

#[derive(SystemParam)]
pub(super) struct SceneAssets<'w> {
    meshes: ResMut<'w, Assets<Mesh>>,
    materials: ResMut<'w, Assets<StandardMaterial>>,
    presets: Option<Res<'w, VfxEffectPresets>>,
}

pub(super) fn sync_scene(
    mut commands: Commands,
    session: Res<ClientGameSession>,
    map: Option<Res<LoadedMapAssets>>,
    brushes: Query<(&InlineBrushModel, &Transform)>,
    mut scene: Local<Scene>,
    mut assets: SceneAssets,
    weather: Option<ResMut<SceneWeatherOverride>>,
) {
    let active = map.as_deref().and_then(|m| m.map_name.as_deref()) == Some("norddal");
    if !active {
        scene.train_model = None;
        scene.span_model = None;
    } else if let Some(map) = &map
        && (map.is_changed() || scene.train_model.is_none())
        && let Some(bsp) = &map.bsp
    {
        let model = |name| {
            bsp.entities
                .iter()
                .find(|ent| ent.get("targetname") == Some(name))
                .and_then(|ent| ent.inline_model_index())
        };
        scene.train_model = model("norddal_train");
        scene.span_model = model("nd_span");
    }
    if !active
        && scene.yard.is_none()
        && scene.package.is_none()
        && scene.train.is_none()
        && scene.fire.is_none()
        && scene.slide.is_none()
        && scene.office.is_none()
        && scene.collapse.is_none()
        && !scene.storm
    {
        return;
    }
    let now = session
        .cgame
        .interpolator
        .snap()
        .map_or(0, |snap| snap.server_time);
    let mut fields = session
        .net
        .as_ref()
        .and_then(|n| n.gamestate())
        .and_then(|gs| gs.configstrings.get(&CS_SCENE))
        .map_or("", String::as_str)
        .split_ascii_whitespace();
    let live = active && fields.next() == Some("norddal");
    let mut value = || {
        fields
            .next()
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(0)
    };
    let storm_end = value();
    let camp = value();
    let slide_at = value();
    let countdown = value();
    let storm = live && storm_end > now;
    if storm != scene.storm
        && let Some(mut weather) = weather
    {
        weather.override_weather = storm.then_some((WeatherKind::Snow, 2.));
        scene.storm = storm;
    }
    // Draw the dispatch independently of the collision world.
    let mut coord = || fields.next()?.parse::<i32>().ok().map(|v| v as f32);
    let package = (|| {
        Some(et_to_bevy_pos(glam::Vec3::new(
            coord()?,
            coord()?,
            coord()?,
        )))
    })();
    toggle(
        &mut commands,
        &mut scene.package,
        live && package.is_some(),
        package.unwrap_or_default(),
        |cmd, root| {
            cmd.spawn((
                ChildOf(root),
                Mesh3d(assets.meshes.add(Cuboid::new(22., 7., 14.))),
                MeshMaterial3d(assets.materials.add(StandardMaterial {
                    base_color: Color::srgb(1., 0.83, 0.55),
                    emissive: LinearRgba::rgb(2., 1.2, 0.25),
                    ..default()
                })),
            ));
            lamp(cmd, root, Vec3::Y * 10., 120_000., 114.);
        },
    );
    if let (Some(id), Some(pos)) = (scene.package, package) {
        commands.entity(id).insert(Transform::from_translation(pos));
    }
    let translation = |idx| {
        brushes
            .iter()
            .find(|(b, _)| b.model_index == idx)
            .map(|(_, t)| t.translation)
    };
    toggle(
        &mut commands,
        &mut scene.yard,
        active,
        Vec3::ZERO,
        |cmd, root| {
            // Use the fixture positions authored with the furniture. Cap both
            // the number and reach of lights from a replacement pack.
            if let Some(bsp) = map.as_ref().and_then(|map| map.bsp.as_ref()) {
                for (pos, intensity, range) in bsp
                    .entities
                    .iter()
                    .filter_map(|ent| {
                        let (intensity, range) = match ent.get("targetname")? {
                            "nd_pendant" => (48_000_000., 248.),
                            "nd_stove" => (6_000_000., 96.),
                            _ => return None,
                        };
                        let pos = ent.origin()?;
                        pos.is_finite().then_some((pos, intensity, range))
                    })
                    .take(32)
                {
                    lamp(cmd, root, et_to_bevy_pos(pos), intensity, range);
                }
            }
            for (x, y, z) in [
                (8624., -404., 2084.),
                (1856., 4652., 804.),
                (11536., -980., 2148.),
                (-5872., 1068., 1956.),
                (4160., -724., 1956.),
                (4928., 5804., 2596.),
            ] {
                mist(
                    cmd,
                    root,
                    et_to_bevy_pos(glam::Vec3::new(x, y, z)),
                    19.,
                    Vec3::new(38., 49., 13.),
                );
            }
            for (x, y, z) in [
                (1792., 4610., 604.),
                (4864., 5760., 2398.),
                (4096., -768., 1754.),
                (4090., -4244., 660.),
                (4090., -3732., 660.),
                (11270., -1024., 1950.),
                (-6138., 1024., 1758.),
                (7296., -208., 1950.),
                (7552., -208., 1950.),
                (8832., -208., 1950.),
                (9088., -208., 1950.),
            ] {
                lamp(
                    cmd,
                    root,
                    et_to_bevy_pos(glam::Vec3::new(x, y, z)),
                    24_000_000.,
                    310.,
                );
            }
            for x in [7712., 7968., 8416., 8672.] {
                lamp(
                    cmd,
                    root,
                    et_to_bevy_pos(glam::Vec3::new(x, -168., 1902.)),
                    17_000_000.,
                    295.,
                );
            }
            // Low pools of light around the clerks' lamps and waiting benches.
            // Short ranges keep the light local to each bay of the ticket hall.
            for (x, y) in [
                (7809., -309.),
                (8613., -309.),
                (7780., -562.),
                (8604., -562.),
            ] {
                lamp(
                    cmd,
                    root,
                    et_to_bevy_pos(glam::Vec3::new(x, y, 1878.)),
                    29_000_000.,
                    167.,
                );
            }
            for x in [7780., 7980., 8210., 8404., 8610.] {
                lamp(
                    cmd,
                    root,
                    et_to_bevy_pos(glam::Vec3::new(x, -448., 1894.)),
                    62_000_000.,
                    305.,
                );
            }
        },
    );
    let train = scene.train_model.and_then(translation);
    let Scene {
        train: train_root,
        gear,
        ..
    } = &mut *scene;
    if train.is_none() && train_root.is_some() {
        *gear = RunningGear::default();
    }
    toggle(
        &mut commands,
        train_root,
        train.is_some(),
        train.unwrap_or_default(),
        |cmd, root| {
            gear.spawn(cmd, root, &mut assets.meshes, &mut assets.materials);
            mist(
                cmd,
                root,
                Vec3::new(76., 190., 0.),
                60.,
                Vec3::new(64., 76., 5.),
            );
            lamp(cmd, root, Vec3::new(-32., 140., 0.), 37_000_000., 540.);
            lamp(cmd, root, Vec3::new(434., 139., 0.), 19_000_000., 143.);
            lamp(cmd, root, Vec3::new(2250., 90., 0.), 17_000_000., 188.);
            for x in [896., 1152., 1408., 1664., 1920., 2176.] {
                lamp(cmd, root, Vec3::new(x, 90., 0.), 31_000_000., 202.);
            }
            for z in [-52., 52.] {
                cmd.spawn((
                    ChildOf(root),
                    Transform::from_xyz(104., 26., z),
                    Visibility::Inherited,
                    SortedSmokeEmitter::smoke_column(
                        3.,
                        Vec4::new(0.86, 0.90, 0.98, 0.36),
                        20.,
                        Vec3::new(20., 18., z * 0.6),
                        1.3,
                    ),
                ));
            }
            lamp(cmd, root, Vec3::new(2320., 88., 0.), 65_000., 124.);
        },
    );
    if let (Some(id), Some(pos)) = (*train_root, train) {
        gear.roll(&mut commands, pos.x);
        commands.entity(id).insert(Transform::from_translation(pos));
    }
    let scene_span = scene.span_model.and_then(translation);
    toggle(
        &mut commands,
        &mut scene.office,
        live && countdown > now && scene_span.is_some_and(|p| p.y > -5.),
        et_to_bevy_pos(glam::Vec3::new(0., -24., 1500.)),
        |cmd, root| {
            lamp(cmd, root, Vec3::ZERO, 30_000_000., 280.);
        },
    );
    toggle(
        &mut commands,
        &mut scene.fire,
        live && camp == 1,
        et_to_bevy_pos(glam::Vec3::new(4352., -4096., 630.)),
        |cmd, root| {
            lamp(cmd, root, Vec3::Y * 90., 5_600_000., 1000.);
            mist(cmd, root, Vec3::Y * 84., 75., Vec3::new(24., 90., 8.));
            if let Some(p) = assets.presets.as_deref() {
                for (x, z, size) in [(0., 0., 108_f32), (-32., 26., 72.), (32., -24., 65.)] {
                    cmd.spawn((
                        ChildOf(root),
                        Transform::from_xyz(x, 4., z),
                        Visibility::Inherited,
                        ParticleEffect::new(p.fx.fire.clone()),
                        VfxSpriteTextures::material(&p.sprites.flame_fire, None),
                        EffectSpawner::new(&SpawnerSettings::rate(46_f32.into())),
                        EffectProperties::default().with_properties([
                            ("size".to_owned(), size.into()),
                            ("drift".to_owned(), (Vec3::Y * 86.).into()),
                        ]),
                    ));
                }
            }
        },
    );
    toggle(
        &mut commands,
        &mut scene.slide,
        live && slide_at > now,
        Vec3::ZERO,
        |cmd, root| {
            for i in -3..=3 {
                mist(
                    cmd,
                    root,
                    Vec3::X * (i as f32 * 118.),
                    200.,
                    Vec3::new(-32., 50., 120.),
                );
            }
        },
    );
    if let Some(id) = scene.slide {
        let t = (slide_at.saturating_sub(now) as f32 / 5000.).clamp(0., 1.);
        let crest = glam::Vec3::new(4144. + 610. * t, 4100. + 1210. * t, 1560. + 680. * t);
        commands
            .entity(id)
            .insert(Transform::from_translation(et_to_bevy_pos(crest)));
    }
    let span = scene.span_model;
    toggle(
        &mut commands,
        &mut scene.collapse,
        live && span.and_then(translation).is_some_and(|p| p.y < -160.),
        Vec3::Y * 48.,
        |cmd, root| {
            for i in -2..=2 {
                mist(cmd, root, Vec3::X * (i as f32 * 192.), 290., Vec3::Y * 310.);
            }
        },
    );
}

//! Presentation of authored escort scenes. Brush motion and timing come from the server.
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy_hanabi::{EffectProperties, EffectSpawner, ParticleEffect, SpawnerSettings};

use super::ClientGameSession;
use crate::audio::PlaySoundEvent;
use crate::render::bsp_loader::{InlineBrushModel, LoadedMapAssets};
use crate::render::coords::et_to_bevy_pos;
use crate::render::egw_world::EgwInstanceEntity;
use crate::vfx::explosions::escort;
use crate::vfx::particles::{VfxEffectPresets, VfxQuality};
use crate::vfx::sorted_smoke::SortedSmokeEmitter;
use crate::vfx::sprites::VfxSpriteTextures;
use crate::vfx::{SceneWeatherOverride, WeatherKind};

use super::mission::Mission;
use etgold_bsp::scenario::Definition;
use std::sync::Arc;

pub(crate) fn storm_strength(end: i32, now: i32, duration: i32) -> f32 {
    if end <= 0 {
        return 0.;
    }
    let remaining = end.saturating_sub(now).clamp(0, duration);
    let t = ((duration - remaining).min(remaining) as f32 / 12_000.).min(1.);
    t * t * (3. - 2. * t)
}

/// The first fixed camera after the train chase overlooks the valley. Match the
/// server camera rather than starting a local timer that drifts for late joins.
pub(crate) fn train_overview(session: &ClientGameSession) -> bool {
    if !session.in_intermission() || session.ready_for_debriefing() {
        return false;
    }
    let Some(mission) = Mission::from_state(&session.cgame.state) else {
        return false;
    };
    let Some(snap) = session.cgame.interpolator.snap() else {
        return false;
    };
    mission.winner == Some(true)
        && mission
            .cfg
            .shots
            .iter()
            .find(|shot| shot.team == mission.cfg.team && !shot.follow)
            .is_some_and(|shot| shot.origin.distance_squared(snap.player_state.origin) < 1.)
}

/// Use the round clock for both horizons and world fog, including late joins.
pub(crate) fn displayed_storm(session: &ClientGameSession) -> Option<f32> {
    if train_overview(session) {
        return None;
    }
    let state = &session.cgame.state;
    let mission = Mission::from_state(state)?;
    mission.cfg.fog?;
    if mission.storm_end <= 0 {
        return None;
    }
    Some(storm_strength(
        mission.storm_end,
        state.server_time_ms,
        mission.cfg.storm_ms,
    ))
}

pub(super) fn scenario_active(state: &etgold_cgame::CGameState) -> bool {
    state.scenario_view().is_some_and(|(_, s)| {
        s.digest.is_none() || s.escort.as_ref().is_some_and(|e| e.winner.is_some())
    })
}

/// Keep the global valley echo playing everywhere. Add the sharp debris as a
/// spatial layer so the mixer tracks the listener throughout the descent.
pub(super) fn nearby_slide(
    state: &etgold_cgame::CGameState,
    cue: &PlaySoundEvent,
) -> Option<PlaySoundEvent> {
    let PlaySoundEvent::Global { path, volume, bus } = cue else {
        return None;
    };
    let cfg = Mission::from_state(state)?.cfg;
    if Some(path.as_str()) != cfg.warning_sound.as_deref() {
        return None;
    }
    Some(PlaySoundEvent::Spatial {
        path: cfg.close_sound.clone()?,
        pos: et_to_bevy_pos(cfg.point("debris")),
        volume: *volume,
        max_distance: 10_000.,
        bus: *bus,
    })
}

/// Tracks whether the currently loaded map has an active escort scenario definition so
/// [`should_sync_scene`] can skip [`sync_scene`] on ordinary maps without taking mutable queries.
#[derive(Resource, Default, Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ScenarioSceneActive(pub bool);

/// Run condition gating [`sync_scene`]: runs when the loaded map changed (to load or tear down a
/// scenario definition) or while an escort scenario is active on the current map.
pub(super) fn should_sync_scene(
    map: Option<Res<LoadedMapAssets>>,
    active: Res<ScenarioSceneActive>,
) -> bool {
    active.0 || map.as_ref().is_some_and(DetectChanges::is_changed)
}

type SceneTransformQuery<'w, 's> =
    Query<'w, 's, &'static mut Transform, (Without<InlineBrushModel>, Without<EgwInstanceEntity>)>;

fn set_scene_transform(
    commands: &mut Commands,
    transforms: &mut SceneTransformQuery<'_, '_>,
    entity: Entity,
    pose: Transform,
) {
    if let Ok(mut tf) = transforms.get_mut(entity) {
        tf.set_if_neq(pose);
    } else {
        commands.entity(entity).insert(pose);
    }
}

#[derive(Default)]
pub(super) struct Scene {
    def: Option<Arc<Definition>>,
    train_model: Option<usize>,
    coach_models: Vec<Option<usize>>,
    coaches: Vec<Option<Entity>>,
    span_model: Option<usize>,
    receiver_shift: f32,
    drift_model: Option<usize>,
    package: Option<Entity>,
    train: Option<Entity>,
    yard: Option<Entity>,
    gear: RunningGear,
    fire: Option<Entity>,
    slide: Option<Entity>,
    office: Option<Entity>,
    collapse: Option<Entity>,
    fragments: Vec<(Entity, Transform, Vec3)>,
    collapse_ms: i32,
    snow_intensity: Option<f32>,
}

// Wheel centres use the local frame of the leading unit. Roll from the
// rendered position so a blocked train, a late join and a restart all agree.
#[derive(Default)]
struct RunningGear {
    hubs: Vec<(Entity, Vec3, f32)>,
    rods: Vec<(Entity, f32)>,
    last_pos: Option<Vec3>,
    distance: f32,
}

impl RunningGear {
    fn spawn(
        &mut self,
        cmd: &mut Commands,
        train: Entity,
        meshes: &mut Assets<Mesh>,
        materials: &mut Assets<StandardMaterial>,
        axles: &[[f32; 2]],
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
        for &[x, r] in axles {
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

    fn roll(
        &mut self,
        cmd: &mut Commands,
        transforms: &mut SceneTransformQuery<'_, '_>,
        pos: Vec3,
        forward: Vec3,
        start: Vec3,
    ) {
        if let Some(previous) = self.last_pos.replace(pos) {
            if previous == pos {
                return;
            }
            if pos.distance_squared(start) < 0.01 {
                self.distance = 0.
            } else {
                self.distance += previous
                    .distance(pos)
                    .copysign((pos - previous).dot(forward));
            }
        }
        let phase = |sign: f32, r: f32| {
            self.distance / r
                + if sign > 0. {
                    0.
                } else {
                    std::f32::consts::FRAC_PI_2
                }
        };
        for &(hub, centre, r) in &self.hubs {
            let rotation = Quat::from_rotation_z(phase(centre.z, r))
                * Quat::from_rotation_x(std::f32::consts::FRAC_PI_2);
            set_scene_transform(
                cmd,
                transforms,
                hub,
                Transform::from_translation(centre)
                    .with_rotation(rotation)
                    .with_scale(Vec3::new(r, 7., r)),
            );
        }
        for &(rod, sign) in &self.rods {
            let (sin, cos) = phase(sign, 28.).sin_cos();
            set_scene_transform(
                cmd,
                transforms,
                rod,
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
    let warm = Color::srgb(1., 0.56, 0.23);
    scene_light(commands, parent, offset, intensity, range, warm);
}

fn scene_light(
    commands: &mut Commands,
    parent: Entity,
    offset: Vec3,
    intensity: f32,
    range: f32,
    color: Color,
) {
    commands.spawn((
        ChildOf(parent),
        Transform::from_translation(offset),
        PointLight {
            color,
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
    quality: Option<Res<'w, VfxQuality>>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn sync_scene(
    mut commands: Commands,
    session: Res<ClientGameSession>,
    map: Option<Res<LoadedMapAssets>>,
    frame: Res<super::LiveFrame>,
    mut brushes: Query<(&InlineBrushModel, &mut Transform, &mut Visibility)>,
    mut props: Query<(&EgwInstanceEntity, &mut Transform), Without<InlineBrushModel>>,
    mut scene_transforms: SceneTransformQuery<'_, '_>,
    mut scene: Local<Scene>,
    mut assets: SceneAssets,
    mut weather: Option<ResMut<SceneWeatherOverride>>,
    mut active: Option<ResMut<ScenarioSceneActive>>,
) {
    if map.as_ref().is_some_and(|m| m.is_changed()) || (map.is_none() && scene.def.is_some()) {
        for entity in [
            scene.train,
            scene.yard,
            scene.office,
            scene.fire,
            scene.slide,
            scene.package,
            scene.collapse,
        ]
        .into_iter()
        .chain(scene.coaches.iter().copied())
        .flatten()
        {
            commands.entity(entity).try_despawn();
        }
        if scene.snow_intensity.is_some()
            && let Some(weather) = weather.as_deref_mut()
        {
            weather.override_weather = None;
        }
        *scene = Scene::default();
        scene.def = map
            .as_ref()
            .and_then(|m| m.egw.as_ref())
            .and_then(|world| Definition::load(&world.manifest));
        if let Some(bsp) = map.as_ref().and_then(|m| m.bsp.as_ref())
            && let Some(def) = scene.def.clone()
            && let Some(cfg) = &def.escort
        {
            let model = |name: &str| {
                bsp.entities
                    .iter()
                    .find(|ent| !name.is_empty() && ent.get("targetname") == Some(name))
                    .and_then(|ent| ent.inline_model_index())
            };
            scene.train_model = model(&cfg.units[0].target);
            scene.coach_models = cfg
                .units
                .iter()
                .skip(1)
                .map(|unit| model(&unit.target))
                .collect();
            scene.coaches = vec![None; cfg.units.len() - 1];
            scene.span_model = model(cfg.target("span"));
            scene.drift_model = model(cfg.target("drift"));
        }
        if let Some(active) = active.as_deref_mut() {
            let has_escort = scene.def.as_ref().is_some_and(|d| d.escort.is_some());
            if active.0 != has_escort {
                active.0 = has_escort;
            }
        }
    }
    let Some(def) = scene.def.clone() else { return };
    let Some(cfg) = def.escort.as_ref() else {
        return;
    };
    let now = frame.cg_time_ms;
    let mission = Mission::from_state(&session.cgame.state).filter(|_| {
        session
            .cgame
            .state
            .scenario
            .as_ref()
            .is_some_and(|s| s.digest == def.digest)
    });
    let live = mission.is_some();
    let (storm_end, camp, slide_at, countdown, package) =
        mission.map_or((0, false, 0, 0, None), |m| {
            (
                m.storm_end,
                m.fire,
                m.slide,
                m.countdown,
                m.pickup.map(et_to_bevy_pos),
            )
        });
    let strength = storm_strength(storm_end, now, cfg.storm_ms);
    let desired_snow = (cfg.snow > 0.).then_some(cfg.snow + 1.55 * strength);
    if desired_snow != scene.snow_intensity
        && let Some(mut weather) = weather
    {
        weather.override_weather = desired_snow.map(|intensity| (WeatherKind::Snow, intensity));
        scene.snow_intensity = desired_snow;
    }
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
        set_scene_transform(
            &mut commands,
            &mut scene_transforms,
            id,
            Transform::from_translation(pos),
        );
    }
    let placement = |idx| {
        brushes
            .iter()
            .find(|(b, _, _)| b.model_index == idx)
            .map(|(_, t, _)| *t)
    };
    toggle(
        &mut commands,
        &mut scene.yard,
        true,
        Vec3::ZERO,
        |cmd, root| {
            // Use the fixture positions authored with the furniture. Cap both
            // the number and reach of lights from a replacement pack.
            if let Some(bsp) = map.as_ref().and_then(|map| map.bsp.as_ref()) {
                for (pos, intensity, range, color) in bsp
                    .entities
                    .iter()
                    .filter_map(|ent| {
                        let name = ent.get("targetname")?;
                        let preset = cfg.lights.iter().find(|l| l.target == name)?;
                        let color = Color::srgb_from_array(preset.color.to_array());
                        let (intensity, range) = (preset.intensity, preset.range);
                        let pos = ent.origin()?;
                        pos.is_finite().then_some((pos, intensity, range, color))
                    })
                    .take(128)
                {
                    scene_light(cmd, root, et_to_bevy_pos(pos), intensity, range, color);
                }
            }
            if let Some(bsp) = map.as_ref().and_then(|map| map.bsp.as_ref()) {
                for pos in bsp
                    .entities
                    .iter()
                    .filter(|e| e.get("targetname") == Some(cfg.target("chimney")))
                    .filter_map(|e| e.origin())
                    .filter(|pos| pos.is_finite())
                    .take(16)
                {
                    mist(
                        cmd,
                        root,
                        et_to_bevy_pos(pos),
                        19.,
                        Vec3::new(38., 49., 13.),
                    );
                }
            }
        },
    );
    for i in 0..scene.coach_models.len() {
        let model = scene.coach_models[i];
        let coach = model.and_then(placement);
        toggle(
            &mut commands,
            &mut scene.coaches[i],
            coach.is_some(),
            Vec3::ZERO,
            |cmd, root| {
                for &[x, y, z, intensity, range] in &cfg.units[i + 1].lamps {
                    lamp(
                        cmd,
                        root,
                        et_to_bevy_pos(Vec3::new(x, y, z)),
                        intensity,
                        range,
                    );
                }
            },
        );
        if let (Some(id), Some(pose)) = (scene.coaches[i], coach) {
            set_scene_transform(&mut commands, &mut scene_transforms, id, pose);
        }
    }
    let train = scene.train_model.and_then(placement);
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
        Vec3::ZERO,
        |cmd, root| {
            for &[x, y, z, intensity, range] in &cfg.units[0].lamps {
                lamp(
                    cmd,
                    root,
                    et_to_bevy_pos(Vec3::new(x, y, z)),
                    intensity,
                    range,
                );
            }
            if cfg.axles.is_empty() {
                return;
            }
            gear.spawn(
                cmd,
                root,
                &mut assets.meshes,
                &mut assets.materials,
                &cfg.axles,
            );
            if let Some(&p) = cfg.points.get("exhaust") {
                mist(cmd, root, et_to_bevy_pos(p), 60., Vec3::new(64., 76., 5.));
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
        },
    );
    if let (Some(id), Some(mut pose)) = (*train_root, train) {
        gear.roll(
            &mut commands,
            &mut scene_transforms,
            pose.translation,
            pose.rotation * Vec3::NEG_X,
            et_to_bevy_pos(cfg.pose(-cfg.units[0].pivot).0),
        );
        pose.translation -= pose.rotation * (Vec3::X * cfg.units[0].pivot);
        set_scene_transform(&mut commands, &mut scene_transforms, id, pose);
    }
    let scene_span = scene.span_model.and_then(placement);
    // The glTF receiver can be attached to the moving span.
    // Follow the falling desk and restore the original height on a round restart.
    let shift = scene_span.map_or(0., |p| p.translation.y);
    if shift != scene.receiver_shift
        && let Some(egw) = map.as_ref().and_then(|m| m.egw.as_ref())
    {
        let receiver = cfg.point("receiver_prop");
        if let Some((prop, mut pose)) = props.iter_mut().find(|(prop, _)| {
            egw.manifest
                .instances
                .get(prop.instance_index)
                .is_some_and(|inst| {
                    inst.origin == receiver.to_array()
                        && Some(inst.model_path.as_str()) == cfg.receiver_model.as_deref()
                })
        }) && let Some(base) = crate::render::egw_world::props::instance_transform(
            &egw.manifest.instances[prop.instance_index],
        ) {
            *pose = scene_span.unwrap_or_default().mul_transform(base);
        }
        scene.receiver_shift = shift;
    }
    toggle(
        &mut commands,
        &mut scene.office,
        live && countdown > now
            && cfg.points.contains_key("alarm")
            && scene_span.is_none_or(|p| p.translation.y > -5.),
        et_to_bevy_pos(cfg.point("alarm")),
        |cmd, root| {
            lamp(cmd, root, Vec3::ZERO, 30_000_000., 280.);
        },
    );
    toggle(
        &mut commands,
        &mut scene.fire,
        live && camp && cfg.points.contains_key("fire"),
        et_to_bevy_pos(cfg.point("fire")),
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
    let quality = assets.quality.as_deref().copied().unwrap_or_default();
    toggle(
        &mut commands,
        &mut scene.slide,
        live && slide_at > now
            && cfg.points.contains_key("front_start")
            && cfg.points.contains_key("front_end"),
        Vec3::ZERO,
        |cmd, root| {
            let duration = cfg.warning_ms.max(1) as f32 * 0.001;
            let elapsed = (duration - slide_at.saturating_sub(now) as f32 * 0.001).max(0.);
            let snow = escort::avalanche(
                et_to_bevy_pos(cfg.point("front_start")),
                et_to_bevy_pos(cfg.point("front_end")),
                duration,
                elapsed,
                quality,
            );
            cmd.entity(root)
                .insert(SortedSmokeEmitter::staged_burst(snow));
        },
    );

    // Trigger once on the first falling snapshot. All positions are in world space:
    // blasts remain at the sheared joints even after the span disappears.
    let falling = live
        && (-1900.0..-0.5).contains(&shift)
        && cfg.points.contains_key("alarm")
        && cfg.points.contains_key("collapse");
    if falling && scene.collapse.is_none() {
        let floor = et_to_bevy_pos(cfg.point("collapse"));
        let office = et_to_bevy_pos(cfg.point("alarm"));
        let root = group(&mut commands, Vec3::ZERO);
        let blast = escort::demolition(office, floor, quality);
        commands
            .entity(root)
            .insert(SortedSmokeEmitter::staged_burst(blast));
        scene.collapse = Some(root);
        scene.collapse_ms = now;

        // Broken rail and truss fragments share one mesh and material. Ballistic
        // motion is sampled from the round clock, independent of render FPS.
        let mesh = assets.meshes.add(Cuboid::new(1., 1., 1.));
        let steel = assets.materials.add(StandardMaterial {
            base_color: Color::srgb(0.19, 0.16, 0.14),
            metallic: 0.65,
            perceptual_roughness: 0.72,
            ..default()
        });
        let count = if quality == VfxQuality::Classic {
            14
        } else {
            32
        };
        for i in 0..count {
            let angle = i as f32 * 2.399_963;
            let (sin, cos) = angle.sin_cos();
            let side = if i % 2 == 0 { -1. } else { 1. };
            let pos = office + Vec3::new(side * 527., 124. + sin * 108., cos * 192.);
            let velocity = Vec3::new(cos * 370., sin * 270. + 100., (angle * 1.7).cos() * 460.);
            let scale = Vec3::new(28. + (i % 7) as f32 * 16., 6., 11. + sin * 6.);
            let pose = Transform::from_translation(pos).with_scale(scale);
            let entity = commands
                .spawn((
                    ChildOf(root),
                    Mesh3d(mesh.clone()),
                    MeshMaterial3d(steel.clone()),
                    pose,
                ))
                .id();
            scene.fragments.push((entity, pose, velocity));
        }
    }
    if let Some(root) = scene.collapse {
        let age = now.saturating_sub(scene.collapse_ms) as f32 * 0.001;
        if !live || shift >= 0. || age < 0. {
            commands.entity(root).try_despawn();
            scene.collapse = None;
            scene.fragments.clear();
        } else {
            let floor = cfg.point("collapse").z;
            scene.fragments.retain(|&(entity, mut pose, velocity)| {
                pose.translation += velocity * age - Vec3::Y * (400. * age * age);
                if pose.translation.y <= floor || age > 3. {
                    commands.entity(entity).try_despawn();
                    return false;
                }
                pose.rotation = Quat::from_scaled_axis(
                    Vec3::new(velocity.z, velocity.x, velocity.y) * (0.012 * age),
                );
                set_scene_transform(&mut commands, &mut scene_transforms, entity, pose);
                true
            });
        }
    }
    // Reveal the actual deposited mesh under the powder front. It remains passable
    // until the server sweeps occupants onto the solid bank at the warning deadline.
    if live
        && (slide_at > 0 || slide_at == -1)
        && let Some(model) = scene.drift_model
    {
        let t = (slide_at.saturating_sub(now) as f32 / (cfg.warning_ms.max(1) as f32 * 0.7))
            .clamp(0., 1.);
        let buried = t * t * (3. - 2. * t);
        for (brush, mut pose, mut visibility) in &mut brushes {
            if brush.model_index == model {
                pose.translation = Vec3::Y * (-1600. * buried);
                *visibility = Visibility::Inherited;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{nearby_slide, storm_strength};
    use crate::audio::{AudioBus, PlaySoundEvent, et_distance_gain};

    #[test]
    fn avalanche_debris_fades_out_before_the_distant_spawns() {
        let mut state = etgold_cgame::CGameState::new();
        let echo = PlaySoundEvent::Global {
            path: "sound/norddal/rumble.wav".into(),
            volume: 1.,
            bus: AudioBus::Effects,
        };
        assert!(nearby_slide(&state, &echo).is_none());
        state.match_info.map_name = "norddal".into();
        crate::bridge::mission::fixture(&mut state);
        state.apply_configstring(922, "norddal 0 0 6000 0 hud 15 45 22016 -9472 waiting 0 0");
        let Some(PlaySoundEvent::Spatial { max_distance, .. }) = nearby_slide(&state, &echo) else {
            panic!("missing nearby debris");
        };
        assert_eq!(et_distance_gain(0., max_distance), 1.);
        let halfway = et_distance_gain(5000., max_distance);
        assert!(halfway > 0. && halfway < 1.);
        assert_eq!(et_distance_gain(15_000., max_distance), 0.);
    }

    #[test]
    fn only_the_train_overview_suppresses_storm_fog() {
        for (camera, clear) in [([0., -4800., 2500.], true), ([-2700., -110., 1850.], false)] {
            let mut session = super::ClientGameSession::default();
            let state = &mut session.cgame.state;
            state.match_info.map_name = "norddal".into();
            crate::bridge::mission::fixture(state);
            state.apply_configstring(
                922,
                "norddal 300000 0 0 0 hud 15 45 22016 -9472 waiting 0 0 train-win",
            );
            session
                .cgame
                .interpolator
                .push_snapshot(etgold_net::Snapshot {
                    valid: true,
                    player_state: etgold_net::PlayerState {
                        pm_type: etgold_cgame::bg_public::PM_INTERMISSION,
                        origin: camera.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                });
            assert_eq!(super::train_overview(&session), clear);
            assert_eq!(super::displayed_storm(&session).is_none(), clear);
        }
    }

    #[test]
    fn blizzard_fades_at_both_ends_of_the_round_clock_interval() {
        let strength = |now| storm_strength(305_000, now, 300_000);
        assert_eq!(strength(5_000), 0.);
        assert_eq!(strength(11_000), 0.5);
        assert_eq!(strength(17_000), 1.);
        assert_eq!(strength(299_000), 0.5);
        assert_eq!(strength(305_000), 0.);
        assert_eq!(storm_strength(0, 0, 300_000), 0.);
    }
}

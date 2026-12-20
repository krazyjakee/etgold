//! Damage feedback systems: overlay spawn, hit sounds / kicks / sector flashes, VFS image
//! loading, view blood and flash fire.

use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::image::ImageSampler;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::tasks::{AsyncComputeTaskPool, Task};
use bevy::window::PrimaryWindow;
use etgold_cgame::{CGameRenderEvent, HitEventKind};

use crate::audio::{AudioBus, PlaySoundEvent};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::viewmodels::PMF_LIMBO;
use crate::render::MapVfsResource;
use crate::ui::hud::{HudHitmarker, HudRoot, visible_if};
use crate::ui::state::{CvarStore, HudViewModel, Team, UiScreen};
use crate::ui::virtual_screen::VirtualScreen;

use super::images::{
    additive_to_alpha, enhance_view_blood_rgba, procedural_hitmarker_image,
    procedural_sector_flash_image, procedural_view_blood_image, procedural_vignette_image,
};
use super::{
    DamageFeedbackState, DamageOverlayImages, DamageSector, FireFlashOverlay, HITSOUNDS_ON,
    LowHealthVignette, MAX_VIEWDAMAGE, VIEW_BLOOD_IMAGES, ViewDamage, ViewDamageBlob,
    flash_fire_alpha, hit_sound, view_damage_fade, view_flash_fire_image,
};

pub(super) fn spawn_damage_overlay_system(
    mut commands: Commands,
    root: Query<Entity, With<HudRoot>>,
) {
    let Ok(root) = root.single() else {
        return;
    };
    let full = || Node {
        position_type: PositionType::Absolute,
        left: Val::Px(0.0),
        top: Val::Px(0.0),
        width: Val::Percent(100.0),
        height: Val::Percent(100.0),
        ..default()
    };
    commands.entity(root).with_children(|hud| {
        // Flames and blood splats sit on the world, behind the HUD (`CG_DrawFlashBlendBehindHUD`).
        hud.spawn((
            FireFlashOverlay,
            full(),
            ImageNode {
                color: Color::NONE,
                image_mode: NodeImageMode::Stretch,
                ..default()
            },
            Visibility::Hidden,
            ZIndex(-2),
        ));
        for i in 0..MAX_VIEWDAMAGE {
            hud.spawn((
                ViewDamageBlob(i),
                Node {
                    position_type: PositionType::Absolute,
                    ..default()
                },
                ImageNode {
                    color: Color::NONE,
                    image_mode: NodeImageMode::Stretch,
                    ..default()
                },
                Visibility::Hidden,
                ZIndex(-2),
            ));
        }
        hud.spawn((
            LowHealthVignette,
            full(),
            ImageNode {
                color: Color::NONE,
                image_mode: NodeImageMode::Stretch,
                ..default()
            },
            Visibility::Hidden,
            ZIndex(-1),
        ));
        let default_vs = VirtualScreen::new(640.0, 480.0, 1.0);
        for sector in DamageSector::ALL {
            let r = sector.screen_rect(&default_vs);
            hud.spawn((
                sector,
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(r.x),
                    top: Val::Px(r.y),
                    width: Val::Px(r.w),
                    height: Val::Px(r.h),
                    ..default()
                },
                ImageNode {
                    color: Color::NONE,
                    image_mode: NodeImageMode::Stretch,
                    ..default()
                },
                Visibility::Hidden,
                ZIndex(-1),
            ));
        }
    });
}

/// Base logical size of the fixed [`HudHitmarker`] node spawned in `hud/spawn.rs`.
const HITMARKER_BASE_SIZE: f32 = 26.0;

/// Scales the fixed-size [`HudHitmarker`] node via [`UiTransform`] instead of resizing `Node`
/// during hitmarker decay.
fn hitmarker_transform(hit_size: f32) -> UiTransform {
    UiTransform::from_scale(Vec2::splat(hit_size / HITMARKER_BASE_SIZE))
}

/// Cached damage-feedback cvars, refreshed only when `CvarRegistry::generation` changes.
#[derive(Default)]
pub(super) struct DamageFeedbackCvars {
    generation: Option<u64>,
    hit_sounds: i32,
    flash_time_ms: f64,
    blood_flash: f32,
}

impl DamageFeedbackCvars {
    fn refresh(&mut self, reg: &etgold_cvar::CvarRegistry) {
        let generation = reg.generation();
        if self.generation == Some(generation) {
            return;
        }
        self.generation = Some(generation);
        let cg_hitsounds = reg.get_i32("cg_hitSounds").unwrap_or(HITSOUNDS_ON);
        let b_hitsounds = reg.get_i32("b_hitsounds").unwrap_or(1);
        self.hit_sounds = if b_hitsounds == 0 { 0 } else { cg_hitsounds };
        let flash_time = reg.get_f32("cg_bloodFlashTime").unwrap_or(1500.0).max(0.0);
        self.flash_time_ms = f64::from(flash_time);
        self.blood_flash = reg.get_f32("cg_bloodFlash").unwrap_or(1.0).clamp(0.0, 1.0);
    }
}

/// Cached view-overlay cvars, refreshed only when `CvarRegistry::generation` changes.
#[derive(Default)]
pub(super) struct ViewOverlayCvars {
    generation: Option<u64>,
    blood_damage_blend: f32,
    fov_x: f32,
}

impl ViewOverlayCvars {
    fn refresh(&mut self, reg: &etgold_cvar::CvarRegistry) {
        let generation = reg.generation();
        if self.generation == Some(generation) {
            return;
        }
        self.generation = Some(generation);
        self.blood_damage_blend = reg
            .get_f32("cg_bloodDamageBlend")
            .unwrap_or(0.0)
            .clamp(0.0, 1.0);
        self.fov_x = reg.get_f32("cg_fov").unwrap_or(90.0).clamp(1.0, 160.0);
    }
}

/// Resolves an ET:Legacy `sound/hitsounds/*.wav` path to No Quarter / Jaymod's
/// `sound/jclient/*.wav` equivalent when the active pure VFS does not ship the Legacy pack.
fn resolve_hit_sound_path<'a>(path: &'a str, vfs: Option<&MapVfsResource>) -> &'a str {
    let Some(vfs) = vfs else {
        return path;
    };
    // Prefer both formats from either pack before falling back to the bundled WAV.
    let alternatives = match path {
        "sound/hitsounds/hit.wav" => [
            "sound/hitsounds/hit.ogg",
            "sound/jclient/hit.wav",
            "sound/jclient/hit.ogg",
        ],
        "sound/hitsounds/hithead.wav" => [
            "sound/hitsounds/hithead.ogg",
            "sound/jclient/hithead.wav",
            "sound/jclient/hithead.ogg",
        ],
        "sound/hitsounds/hitteam.wav" => [
            "sound/hitsounds/hitteam.ogg",
            "sound/jclient/hitteam.wav",
            "sound/jclient/hitteam.ogg",
        ],
        _ => return path,
    };
    std::iter::once(path)
        .chain(alternatives)
        .find(|name| vfs.vfs.exists(name))
        .unwrap_or(path)
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(super) fn update_damage_feedback_system(
    time: Res<Time>,
    screen: Option<Res<State<UiScreen>>>,
    cvars: Res<CvarStore>,
    ui_scale: Res<UiScale>,
    overlay: Res<DamageOverlayImages>,
    vfs: Option<Res<MapVfsResource>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut hud: ResMut<HudViewModel>,
    mut state: ResMut<DamageFeedbackState>,
    mut sounds: MessageWriter<PlaySoundEvent>,
    mut last_viewport: Local<(f32, f32, f32)>,
    mut cvar_cache: Local<DamageFeedbackCvars>,
    mut hitmarker: Query<
        (&mut UiTransform, &mut ImageNode, &mut Visibility),
        (
            With<HudHitmarker>,
            Without<LowHealthVignette>,
            Without<DamageSector>,
            Without<FireFlashOverlay>,
            Without<ViewDamageBlob>,
        ),
    >,
    mut sectors: Query<
        (&DamageSector, &mut Node, &mut ImageNode, &mut Visibility),
        (
            Without<LowHealthVignette>,
            Without<HudHitmarker>,
            Without<FireFlashOverlay>,
            Without<ViewDamageBlob>,
        ),
    >,
    mut vignette: Query<
        (&mut ImageNode, &mut Visibility),
        (
            With<LowHealthVignette>,
            Without<HudHitmarker>,
            Without<DamageSector>,
            Without<FireFlashOverlay>,
            Without<ViewDamageBlob>,
        ),
    >,
) {
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }
    cvar_cache.refresh(&cvars.0);
    let inv = 1.0 / ui_scale.0.max(0.01);
    let vs = windows
        .single()
        .ok()
        .map(|w| VirtualScreen::new(w.width(), w.height(), 1.0));
    let viewport_key = vs
        .as_ref()
        .map_or((0.0, 0.0, inv), |v| (v.width, v.height, inv));
    let viewport_changed = *last_viewport != viewport_key;
    if viewport_changed {
        *last_viewport = viewport_key;
    }
    let now = time.elapsed_secs_f64() * 1000.0;
    if !hud.feedback.hits.is_empty() {
        let bits = cvar_cache.hit_sounds;
        for kind in std::mem::take(&mut hud.feedback.hits) {
            if let Some(path) = hit_sound(kind, bits) {
                let resolved = resolve_hit_sound_path(path, vfs.as_deref());
                sounds.write(PlaySoundEvent::Global {
                    path: resolved.to_owned(),
                    volume: 1.0,
                    bus: AudioBus::Effects,
                });
            }
            state.last_hit = Some(kind);
            hud.crosshair.hitmarker_alpha = 1.0;
        }
    }
    let flash_time = cvar_cache.flash_time_ms;
    if !hud.feedback.damage.is_empty() {
        for hit in std::mem::take(&mut hud.feedback.damage) {
            state.flash_until_ms = now + flash_time;
            state.flash_angle = hit.angle_deg;
            let duration =
                f64::from(hit.kick * 50.0 * if hit.angle_deg.is_none() { 3.0 } else { 1.0 });
            state.blend_until_ms = now + duration;
            state.blend_duration_ms = duration.max(1.0);
            state.push_view_damage(ViewDamage::from_hit(now, hit.angle_deg, hit.kick));
        }
    }

    // Hitmarker (alpha decays in `update_hud_metrics_system`).
    let alpha = hud.crosshair.hitmarker_alpha;
    let rgb = match state.last_hit {
        Some(HitEventKind::Head) => (1.0, 0.85, 0.1),
        Some(HitEventKind::Team) => (0.3, 0.55, 1.0),
        _ => (0.95, 0.22, 0.18),
    };
    let hit_px = vs.as_ref().map_or(1.0, |v| v.scale) * hud.hud_scale.clamp(0.5, 2.0) * inv;
    let hit_size = (HITMARKER_BASE_SIZE * hit_px * (1.0 + 0.24 * alpha * alpha))
        .round()
        .max(12.0);
    let target_transform = hitmarker_transform(hit_size);
    for (mut transform, mut image, mut vis) in &mut hitmarker {
        if alpha > 0.01
            && let Some(handle) = &overlay.hitmarker
        {
            if image.image != *handle {
                image.image = handle.clone();
            }
            let color = Color::srgba(rgb.0, rgb.1, rgb.2, alpha);
            if image.color != color {
                image.color = color;
            }
            if *transform != target_transform {
                *transform = target_transform;
            }
            vis.set_if_neq(Visibility::Inherited);
        } else {
            vis.set_if_neq(Visibility::Hidden);
        }
    }

    // `CG_DrawFlashDamage` with smooth ease-out decay. Omnidirectional hits (`flash_angle == None`)
    // drive the seamless full-perimeter radial vignette instead of stacking 8 overlapping boxes.
    let flash = cvar_cache.blood_flash;
    let flash_alpha = if flash > 0.0 && flash_time > 0.0 && state.flash_until_ms > now {
        let t = (((state.flash_until_ms - now) / flash_time) as f32).clamp(0.0, 1.0);
        t.powf(1.55) * flash
    } else {
        0.0
    };
    let active = state.flash_angle.map(DamageSector::from_angle);
    for (sector, mut node, mut image, mut vis) in &mut sectors {
        if viewport_changed && let Some(vs) = &vs {
            let r = sector.screen_rect(vs);
            let (left, top, width, height) = (
                Val::Px(r.x * inv),
                Val::Px(r.y * inv),
                Val::Px(r.w * inv),
                Val::Px(r.h * inv),
            );
            if node.left != left || node.top != top || node.width != width || node.height != height
            {
                node.left = left;
                node.top = top;
                node.width = width;
                node.height = height;
            }
        }
        let a = if active == Some(*sector) {
            flash_alpha * 0.80
        } else {
            0.0
        };
        if let Some(handle) = &overlay.sectors[sector.index()] {
            if image.image != *handle {
                image.image = handle.clone();
            }
            let color = Color::srgba(1.0, 1.0, 1.0, a);
            if image.color != color {
                image.color = color;
            }
            vis.set_if_neq(visible_if(a > 0.0));
        } else {
            vis.set_if_neq(Visibility::Hidden);
        }
    }

    // Low-health pulse (<= 25 % health, alive players only) blended seamlessly with any
    // omnidirectional hit surround flash (`flash_angle == None`).
    let max_hp = hud.max_health.max(1);
    let low = hud.team != Team::Spectator && hud.health > 0 && hud.health * 4 <= max_hp;
    let low_pulse = if low {
        let hp_frac = (hud.health as f32 / (max_hp as f32 * 0.25)).clamp(0.0, 1.0);
        let severity = 1.0 - hp_frac;
        let wave = 0.72 + 0.28 * (time.elapsed_secs() * 4.5).sin();
        (0.28 + 0.34 * severity) * wave
    } else {
        0.0
    };
    let omni_flash = if active.is_none() {
        flash_alpha * 0.68
    } else {
        0.0
    };
    let pulse = low_pulse.max(omni_flash);
    for (mut image, mut vis) in &mut vignette {
        if let Some(handle) = &overlay.vignette {
            if image.image != *handle {
                image.image = handle.clone();
            }
            let color = Color::srgba(1.0, 1.0, 1.0, pulse);
            if image.color != color {
                image.color = color;
            }
            vis.set_if_neq(visible_if(pulse > 0.0));
        } else {
            vis.set_if_neq(Visibility::Hidden);
        }
    }
}

struct DamageOverlayDecodeOutput {
    source: Option<u64>,
    static_art: Option<(Image, Image, [Image; 8])>,
    blood: [Image; 5],
    fire: Vec<Image>,
}

#[derive(Resource, Default)]
pub(super) struct DamageOverlayAsyncLoader {
    task: Option<Task<DamageOverlayDecodeOutput>>,
    in_flight_source: Option<Option<u64>>,
}

pub(super) fn should_load_damage_overlay_images(
    vfs: Option<Res<MapVfsResource>>,
    overlay: Res<DamageOverlayImages>,
    images: Option<Res<Assets<Image>>>,
    loader: Res<DamageOverlayAsyncLoader>,
) -> bool {
    if images.is_none() {
        return false;
    }
    if loader.task.is_some() {
        return true;
    }
    let source = vfs.as_ref().map(|v| v.vfs.active_layer_signature());
    !overlay.initialized || source != overlay.source
}

fn decode_damage_overlay_off_thread(
    vfs: Option<Arc<etgold_vfs::Vfs>>,
    source: Option<u64>,
    build_static: bool,
) -> DamageOverlayDecodeOutput {
    let static_art = build_static.then(|| {
        (
            procedural_vignette_image(),
            procedural_hitmarker_image(),
            std::array::from_fn(|i| procedural_sector_flash_image(DamageSector::ALL[i])),
        )
    });
    let mut blood_opt: [Option<Image>; 5] = [None, None, None, None, None];
    let mut fire = Vec::new();
    if let Some(vfs) = vfs {
        for (slot, path) in blood_opt.iter_mut().zip(VIEW_BLOOD_IMAGES) {
            *slot = crate::ui::vfs_assets::resolve_image_path(path, |p| vfs.exists(p)).and_then(
                |resolved| {
                    let bytes = vfs.read_bytes(&resolved).ok()?;
                    let rgba = crate::ui::vfs_assets::decode_rgba(&bytes, &resolved)?;
                    let (w, h) = (rgba.width(), rgba.height());
                    let mut raw = rgba.into_raw();
                    enhance_view_blood_rgba(&mut raw);
                    let mut image = Image::new(
                        Extent3d {
                            width: w.max(1),
                            height: h.max(1),
                            depth_or_array_layers: 1,
                        },
                        TextureDimension::D2,
                        raw,
                        TextureFormat::Rgba8UnormSrgb,
                        RenderAssetUsages::RENDER_WORLD,
                    );
                    image.sampler = ImageSampler::linear();
                    Some(image)
                },
            );
        }
        for i in 0..16 {
            let path = view_flash_fire_image(i);
            let Some(rgba) = crate::ui::vfs_assets::resolve_image_path(&path, |p| vfs.exists(p))
                .and_then(|resolved| {
                    let bytes = vfs.read_bytes(&resolved).ok()?;
                    crate::ui::vfs_assets::decode_rgba(&bytes, &resolved)
                })
            else {
                break;
            };
            let (w, h) = (rgba.width(), rgba.height());
            let mut image = Image::new(
                Extent3d {
                    width: w.max(1),
                    height: h.max(1),
                    depth_or_array_layers: 1,
                },
                TextureDimension::D2,
                additive_to_alpha(rgba.into_raw()),
                TextureFormat::Rgba8UnormSrgb,
                RenderAssetUsages::RENDER_WORLD,
            );
            image.sampler = ImageSampler::linear();
            fire.push(image);
        }
    }
    // Fill any missing `viewBloodBlend` frames with crisp organic procedural blood splatters.
    let blood = std::array::from_fn(|idx| {
        blood_opt[idx]
            .take()
            .unwrap_or_else(|| procedural_view_blood_image(idx))
    });
    DamageOverlayDecodeOutput {
        source,
        static_art,
        blood,
        fire,
    }
}

fn commit_damage_overlay_output(
    out: DamageOverlayDecodeOutput,
    overlay: &mut DamageOverlayImages,
    images: &mut Assets<Image>,
) {
    if let Some((vignette, hitmarker, sectors)) = out.static_art {
        overlay.vignette = Some(images.add(vignette));
        overlay.hitmarker = Some(images.add(hitmarker));
        for (slot, img) in overlay.sectors.iter_mut().zip(sectors) {
            *slot = Some(images.add(img));
        }
        overlay.initialized = true;
    }
    overlay.source = out.source;
    for (slot, img) in overlay.blood.iter_mut().zip(out.blood) {
        *slot = Some(images.add(img));
    }
    overlay.fire.clear();
    for img in out.fire {
        overlay.fire.push(images.add(img));
    }
}

/// Loads (or synthesizes fallbacks for) the blood splat, directional blood mist, low-health
/// vignette, and on-fire overlay textures off-thread whenever the mounted VFS changes.
pub(super) fn load_damage_overlay_images_system(
    vfs: Option<Res<MapVfsResource>>,
    mut overlay: ResMut<DamageOverlayImages>,
    images: Option<ResMut<Assets<Image>>>,
    mut loader: ResMut<DamageOverlayAsyncLoader>,
) {
    let Some(mut images) = images else {
        return;
    };
    let source = vfs.as_ref().map(|v| v.vfs.active_layer_signature());
    if let Some(task) = loader.task.as_mut() {
        if let Some(out) = bevy::tasks::futures::check_ready(task) {
            loader.task = None;
            loader.in_flight_source = None;
            if out.source == source {
                commit_damage_overlay_output(out, &mut overlay, &mut images);
                return;
            }
        } else if loader.in_flight_source == Some(source) {
            return;
        } else {
            loader.task = None;
            loader.in_flight_source = None;
        }
    }
    if overlay.initialized && source == overlay.source {
        return;
    }
    let build_static = !overlay.initialized;
    let vfs_arc = vfs.as_ref().map(|v| Arc::clone(&v.vfs));
    if let Some(pool) = AsyncComputeTaskPool::try_get() {
        loader.in_flight_source = Some(source);
        loader.task =
            Some(pool.spawn(async move {
                decode_damage_overlay_off_thread(vfs_arc, source, build_static)
            }));
    } else {
        let out = decode_damage_overlay_off_thread(vfs_arc, source, build_static);
        commit_damage_overlay_output(out, &mut overlay, &mut images);
    }
}

/// Blood splats (`CG_DamageBlendBlob`, `cg_bloodDamageBlend` opacity, default off) and the
/// first-person flames while burning (`CG_DrawFlashFire`: the first second after each
/// `ps.onFireStart`, pulsing, not in third person or limbo).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(super) fn update_view_overlays_system(
    time: Res<Time>,
    screen: Option<Res<State<UiScreen>>>,
    cvars: Res<CvarStore>,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    overlay: Res<DamageOverlayImages>,
    mut state: ResMut<DamageFeedbackState>,
    windows: Query<&Window, With<PrimaryWindow>>,
    ui_scale: Res<UiScale>,
    mut third_person: Local<bool>,
    mut cvar_cache: Local<ViewOverlayCvars>,
    mut fire_q: Query<(&mut ImageNode, &mut Visibility), With<FireFlashOverlay>>,
    mut blobs: Query<
        (&ViewDamageBlob, &mut Node, &mut ImageNode, &mut Visibility),
        Without<FireFlashOverlay>,
    >,
) {
    let in_game = screen.is_none_or(|s| *s.get() == UiScreen::InGame);
    let now = time.elapsed_secs_f64() * 1000.0;
    cvar_cache.refresh(&cvars.0);

    // `CG_DrawFlashFire`.
    let live = frame.as_deref().filter(|f| f.active);
    if let Some(f) = live {
        for ev in f.output.render.iter().rev() {
            if let CGameRenderEvent::CameraUpdate {
                third_person: tp, ..
            } = ev
            {
                *third_person = *tp;
                break;
            }
        }
    }
    let fire = match (live, session.as_deref()) {
        (Some(f), Some(session)) if in_game => {
            match session.cgame.interpolator.snap().map(|s| &s.player_state) {
                Some(ps) if !*third_person && ps.pm_flags & PMF_LIMBO == 0 => {
                    if ps.on_fire_start <= 0 && state.no_fire_time == f.cg_time_ms {
                        0.0
                    } else {
                        // Update `no_fire_time` without flagging `DamageFeedbackState` changed
                        // every gameplay frame.
                        flash_fire_alpha(
                            f.cg_time_ms,
                            ps.on_fire_start,
                            &mut state.bypass_change_detection().no_fire_time,
                        )
                        .max(0.0)
                    }
                }
                _ => 0.0,
            }
        }
        _ => 0.0,
    };
    let fire_frame = live.map_or(0, |f| (f.cg_time_ms / 50).rem_euclid(16) as usize);
    for (mut image, mut vis) in &mut fire_q {
        match overlay.fire.get(fire_frame % overlay.fire.len().max(1)) {
            Some(handle) if fire > 0.0 => {
                if image.image != *handle {
                    image.image = handle.clone();
                }
                let next_color = Color::srgba(1.0, 1.0, 1.0, fire);
                if image.color != next_color {
                    image.color = next_color;
                }
                vis.set_if_neq(Visibility::Inherited);
            }
            _ => {
                vis.set_if_neq(Visibility::Hidden);
            }
        }
    }

    // `CG_DamageBlendBlob`: sprites 8 units in front of the eye, projected with `cg_fov`.
    let blend = cvar_cache.blood_damage_blend;
    let window = windows
        .single()
        .ok()
        .map(|w| Vec2::new(w.width(), w.height()));
    let inv = 1.0 / ui_scale.0.max(0.01);
    let fov_x = cvar_cache.fov_x;
    for (blob, mut node, mut image, mut vis) in &mut blobs {
        let sprite = state.view_damage[blob.0].blob(now);
        let (Some((frame_idx, offset, radius)), Some(size), true) =
            (sprite, window, blend > 0.0 && in_game)
        else {
            if sprite.is_none() && state.view_damage[blob.0].value != 0.0 {
                state.view_damage[blob.0].value = 0.0;
            }
            vis.set_if_neq(Visibility::Hidden);
            continue;
        };
        let Some(handle) = &overlay.blood[frame_idx] else {
            vis.set_if_neq(Visibility::Hidden);
            continue;
        };
        let half_w = size.x * 0.5;
        // Pixels per unit at depth 8 (`tan(fov_x / 2)` maps to the half width).
        let px_per_unit = half_w / (8.0 * (fov_x.to_radians() * 0.5).tan());
        let centre = Vec2::new(
            half_w + offset.x * px_per_unit,
            size.y * 0.5 - offset.y * px_per_unit,
        );
        let r = radius * px_per_unit;
        let left = Val::Px(((centre.x - r) * inv).round());
        let top = Val::Px(((centre.y - r) * inv).round());
        let diam = Val::Px((2.0 * r * inv).round());
        if node.left != left || node.top != top || node.width != diam || node.height != diam {
            node.left = left;
            node.top = top;
            node.width = diam;
            node.height = diam;
        }
        if image.image != *handle {
            image.image = handle.clone();
        }
        let vd = state.view_damage[blob.0];
        let frac = ((now - vd.time_ms) / vd.duration_ms.max(1.0)) as f32;
        let next_color = Color::srgba(1.0, 1.0, 1.0, blend * view_damage_fade(frac));
        if image.color != next_color {
            image.color = next_color;
        }
        vis.set_if_neq(Visibility::Inherited);
    }
}

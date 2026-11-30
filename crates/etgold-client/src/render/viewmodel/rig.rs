//! First-person viewmodel ECS rig, CPU-animated `.md3` mesh updater, cached weapon
//! hierarchies, and [`ViewModelRig`] / [`ViewModelAssetParams`] builders.

use std::sync::Arc;

use bevy::camera::visibility::RenderLayers;
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use etgold_models::{Md3Model, SkinMapping, TagPose, WeapLerpFrame};
use etgold_physics::weapon::ATTRIBUT_AKIMBO;
use etgold_physics::weapon_entry;

use super::math::{
    ProneCrawlTracker, adjusted_mod_tag, carries_rifle_grenade_mod, carries_scope_mods,
    is_set_mortar, mod_model_attachments, mounted_tank_mg_brass, mounted_tank_mg_model_candidates,
};
use super::{
    MOUNTED_TANK_BROWNING_KEY, MOUNTED_TANK_FALLBACK_FLASH, MOUNTED_TANK_MG42_KEY, WP_AMMO,
    WP_GARAND, WP_GARAND_SCOPE, WP_MEDIC_SYRINGE, WP_MOBILE_BROWNING, WP_MOBILE_MG42,
    WP_SATCHEL_DET,
};
use crate::bridge::world::FirstPersonViewModel;
use crate::render::bsp_loader::TextureCache;
use crate::render::material::{LightgridVariantKey, Q3EnhancedMaterial, Q3MaterialAnimations};
use crate::render::models::{
    ModelMaterial, Q3ModelAssetCtx, evaluated_mesh_to_bevy_mesh, md3_parts_q3, md3_parts_q3_custom,
    model_material_q3, tag_model_deform_entity, tag_pose_to_bevy,
    update_bevy_mesh_positions_normals_in_place,
};
use crate::render::presets::RenderSettings;
use crate::render::weapons::{
    EjectBrassFunc, WeaponAssetCache, WeaponAssets, select_team_skin, third_person_skin,
    weapon_draws_muzzle_flash_model,
};

/// Per-surface CPU-animated vertex model.
#[derive(Debug, Clone)]
pub(super) struct AnimatedModel {
    pub(super) model: Arc<Md3Model>,
    pub(super) surfaces: Vec<(usize, Handle<Mesh>)>,
    pub(super) last: Option<(usize, usize, u32, bool)>,
}

impl AnimatedModel {
    fn clamp(&self, frame: usize) -> usize {
        frame.min(self.model.frames.len().saturating_sub(1))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn update(
        &mut self,
        meshes: &mut Assets<Mesh>,
        old: usize,
        frame: usize,
        backlerp: f32,
        smooth: bool,
        positions: &mut Vec<glam::Vec3>,
        normals: &mut Vec<glam::Vec3>,
    ) {
        let (ko, kf, kq) = pose_key_with_smooth(old, frame, backlerp, smooth);
        let key = (ko, kf, kq, smooth);
        if self.last == Some(key) {
            return;
        }
        self.last = Some(key);
        for (idx, handle) in &self.surfaces {
            let Some(surface) = self.model.surfaces.get(*idx) else {
                continue;
            };
            let n = surface.num_frames.saturating_sub(1);
            if self
                .model
                .evaluate_surface_into(*idx, old.min(n), frame.min(n), backlerp, positions, normals)
                .is_ok()
                && let Some(mut mesh) = meshes.get_mut(handle)
            {
                update_bevy_mesh_positions_normals_in_place(&mut mesh, positions, normals);
            }
        }
    }

    pub(super) fn tag(
        &self,
        index: Option<usize>,
        old: usize,
        frame: usize,
        backlerp: f32,
    ) -> Option<TagPose> {
        self.model.interpolate_tag_pose_by_index(
            index?,
            self.clamp(old),
            self.clamp(frame),
            backlerp,
        )
    }
}

/// Quantization steps for viewmodel MD3 `backlerp` (12 substeps per keyframe keeps animations
/// fluid while cutting per-frame CPU vertex interpolation + GPU mesh re-uploads).
const VIEWMODEL_BACKLERP_STEPS: f32 = 12.0;

/// Fine sub-frame quantization for first-person viewmodel MD3 `backlerp` when Visual Lab
/// `r_expSmoothAnimations` is enabled (1024 substeps per keyframe gives continuous per-frame
/// updates on 144–360+ Hz displays while still skipping stationary/held frames).
const SMOOTH_VIEWMODEL_BACKLERP_STEPS: f32 = 1024.0;

/// Vertex-pose cache key of an `(old, frame, backlerp)` lerp: lerps that evaluate to the same
/// single frame (`old == frame`, `backlerp` 0 or 1) share one key, and intermediate blends are
/// quantized to [`VIEWMODEL_BACKLERP_STEPS`] so a held or slowly moving frame is not re-uploaded
/// on every single render tick.
#[cfg(test)]
pub(super) fn pose_key(old: usize, frame: usize, backlerp: f32) -> (usize, usize, u32) {
    pose_key_with_smooth(old, frame, backlerp, false)
}

/// Vertex-pose cache key supporting continuous sub-frame resolution when `smooth`
/// (`r_expSmoothAnimations`) is enabled.
pub(super) fn pose_key_with_smooth(
    old: usize,
    frame: usize,
    backlerp: f32,
    smooth: bool,
) -> (usize, usize, u32) {
    let steps = if smooth {
        SMOOTH_VIEWMODEL_BACKLERP_STEPS
    } else {
        VIEWMODEL_BACKLERP_STEPS
    };
    let back = if backlerp.is_finite() {
        backlerp.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let q = (back * steps).round() as u32;
    let max_q = steps as u32;
    if old == frame || q == 0 {
        (frame, frame, 0)
    } else if q >= max_q {
        (old, old, 0)
    } else {
        (old, frame, q)
    }
}

/// Records a lit viewmodel surface material with its base albedo tint and makes it
/// lightgrid-only ([`ModelMaterial::make_lightgrid_only`]): ET lights the first-person weapon
/// and hands from the BSP lightgrid at the eye, never from the world sun or specular.
pub(super) fn collect_lit_material(
    material: &ModelMaterial,
    ctx: &mut Q3ModelAssetCtx<'_>,
    lit_materials: &mut Vec<(ModelMaterial, Color)>,
) {
    if material.receives_lightgrid(ctx.materials, ctx.q3_materials) {
        let base = material.base_color(ctx.materials, ctx.q3_materials);
        material.make_lightgrid_only(ctx.materials, ctx.q3_materials);
        lit_materials.push((material.clone(), base));
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_animated(
    commands: &mut Commands,
    parent: Entity,
    model: Arc<Md3Model>,
    skin: Option<&SkinMapping>,
    custom_shader: Option<&str>,
    ctx: &mut Q3ModelAssetCtx<'_>,
    lit_materials: &mut Vec<(ModelMaterial, Color)>,
) -> AnimatedModel {
    let mut surfaces = Vec::new();
    for idx in 0..model.surfaces.len() {
        let Ok(eval) = model.evaluate_surface(idx, 0, 0, 0.0) else {
            continue;
        };
        let Some(resolved) = model.resolve_shader(idx, skin) else {
            continue;
        };
        let material = custom_shader
            .and_then(|s| model_material_q3(ctx, s))
            .or_else(|| model_material_q3(ctx, resolved));
        let Some(material) = material else {
            continue;
        };
        collect_lit_material(&material, ctx, lit_materials);
        let mesh = ctx.meshes.add(evaluated_mesh_to_bevy_mesh(&eval));
        let child = material.spawn_child(
            commands,
            mesh.clone(),
            Transform::IDENTITY,
            parent,
            false,
            None,
        );
        // Viewmodel meshes are updated in place every animation substep and always stay near
        // the camera: skip Bevy's automatic per-mutation AABB recomputation. Keep them on
        // layer 0 so multiview PIP tagging never leaks first-person arms/weapons into PIPs.
        commands.entity(child).insert((
            bevy::camera::primitives::Aabb::from_min_max(Vec3::splat(-64.0), Vec3::splat(64.0)),
            bevy::camera::visibility::NoAutoAabb,
            RenderLayers::layer(0),
        ));
        surfaces.push((idx, mesh));
    }
    AnimatedModel {
        model,
        surfaces,
        last: None,
    }
}

/// Spawns a static `modModel` subpart node under `parent` with an optional `customShader`
/// override (gracefully falling back to the model's default surface shaders if unavailable).
#[allow(clippy::too_many_arguments)]
fn spawn_static_mod_node(
    commands: &mut Commands,
    parent: Entity,
    name: &'static str,
    model: &Md3Model,
    custom_shader: Option<&str>,
    ctx: &mut Q3ModelAssetCtx<'_>,
    lit_materials: &mut Vec<(ModelMaterial, Color)>,
) -> Entity {
    let node = commands
        .spawn((
            Name::new(name),
            Transform::IDENTITY,
            Visibility::Hidden,
            ChildOf(parent),
        ))
        .id();
    let parts: Vec<_> = if let Some(shader) = custom_shader {
        let custom: Vec<_> = md3_parts_q3_custom(model, 0, None, Some(shader), ctx)
            .into_iter()
            .map(|(_, mesh, material)| (mesh, material))
            .collect();
        if custom.is_empty() {
            md3_parts_q3(model, 0, None, ctx)
        } else {
            custom
        }
    } else {
        md3_parts_q3(model, 0, None, ctx)
    };
    for (mesh, material) in parts {
        collect_lit_material(&material, ctx, lit_materials);
        let child = material.spawn_child(
            commands,
            mesh.clone(),
            Transform::IDENTITY,
            node,
            false,
            None,
        );
        commands.entity(child).insert(RenderLayers::layer(0));
        tag_model_deform_entity(commands, child, &mesh, ctx.material_animations);
    }
    node
}

/// Spawns the root first-person viewmodel entity tagged with [`FirstPersonViewModel`] so
/// `With<FirstPersonViewModel>` / `Without<FirstPersonViewModel>` queries match in
/// `bridge::world` and `render::multiview`.
pub fn spawn_viewmodel_root(commands: &mut Commands) -> Entity {
    commands
        .spawn((
            Name::new("FirstPersonViewModel"),
            FirstPersonViewModel,
            Transform::IDENTITY,
            Visibility::Hidden,
        ))
        .id()
}

/// Bundled asset resources for [`sync_viewmodel_system`].
#[derive(SystemParam)]
pub struct ViewModelAssetParams<'w> {
    pub(super) meshes: ResMut<'w, Assets<Mesh>>,
    pub(super) materials: ResMut<'w, Assets<StandardMaterial>>,
    pub(super) q3_materials: ResMut<'w, Assets<Q3EnhancedMaterial>>,
    pub(super) material_animations: ResMut<'w, Q3MaterialAnimations>,
    pub(super) images: ResMut<'w, Assets<Image>>,
    pub(super) textures: ResMut<'w, TextureCache>,
    pub(super) settings: Res<'w, RenderSettings>,
}

#[derive(Debug, Clone)]
pub(super) struct PartRig {
    pub(super) index: usize,
    /// Index of the part's hand tag in the hands model (resolved once at build).
    pub(super) hands_tag: Option<usize>,
    /// Deployed mortar `W_PART_3` tag indices `[tag_barrel4, tag_barrel5]` for attaching bipod
    /// legs `W_PART_4` / `W_PART_5` (`cg_weapons.c:2165-2171`).
    pub(super) mortar_leg_tags: [Option<usize>; 2],
    pub(super) node: Entity,
    pub(super) anim: AnimatedModel,
}

/// First-person `WP_SATCHEL_DET` range indicator lights and distance dial needle attached on
/// `W_PART_1` (`cg_weapons.c:2099-2153`).
#[derive(Debug, Clone, Copy)]
pub(super) struct SatchelDetParts {
    pub(super) tag_rlight: Option<usize>,
    pub(super) tag_glight: Option<usize>,
    pub(super) tag_needle: Option<usize>,
    /// `(in_range: modModels[2], out_of_range: modModels[3])`.
    pub(super) rlight_nodes: Option<(Entity, Entity)>,
    /// `(in_range: modModels[5], out_of_range: modModels[4])`.
    pub(super) glight_nodes: Option<(Entity, Entity)>,
    /// Dial needle (`modModels[1]` with shader `modModels[2]`).
    pub(super) needle_node: Option<Entity>,
}

/// The built entities, models and materials of one `(weapon, team, shader_variant)` viewmodel.
pub(super) struct ViewModelContent {
    pub(super) entity: Entity,
    pub(super) assets: Arc<WeaponAssets>,
    pub(super) hands: Option<AnimatedModel>,
    /// Index of `tag_weapon` in the hands model.
    pub(super) hands_tag_weapon: Option<usize>,
    pub(super) gun_node: Entity,
    /// The gun's (static) `tag_flash` pose.
    pub(super) flash_tag: Option<TagPose>,
    pub(super) flash_node: Entity,
    /// Akimbo pistols: both muzzles are hands tags (`tag_flash2` for `EV_FIRE_WEAPON`,
    /// `tag_flash` for `EV_FIRE_WEAPONB`) with one flash node each, children of the content.
    pub(super) akimbo: Option<AkimboFlashes>,
    /// Hands `tag_brass` indices by fire hand (`[EV_FIRE_WEAPON, EV_FIRE_WEAPONB]`).
    pub(super) hands_tag_brass: [Option<usize>; 2],
    /// `ejectBrassFunc` and `firstPerson.ejectBrassOffset` (forward, right, up).
    pub(super) brass: Option<(EjectBrassFunc, glam::Vec3)>,
    /// Rifle grenade (`modModels[0]` on hands' animated `tag_scope` or gun's `tag_flash`) for
    /// `WP_M7` / `WP_GPG40` / `WP_CARBINE` / `WP_KAR98`.
    pub(super) rifle_grenade: Option<(Option<usize>, Entity)>,
    /// Satchel detonator range lights and dial needle on `W_PART_1` (`WP_SATCHEL_DET`).
    pub(super) satchel_det: Option<SatchelDetParts>,
    pub(super) parts: Vec<PartRig>,
    /// Lit viewmodel surface materials (hands, gun, parts; excludes additive flashes) paired
    /// with their base albedo tint for per-frame BSP lightgrid modulation.
    pub(super) lit_materials: Vec<(ModelMaterial, Color)>,
    pub(super) last_lightgrid: Option<LightgridVariantKey>,
    /// Last quantized barrel-heat level applied to mounted tank MG materials (`0..=31`).
    pub(super) last_heat_q: Option<u8>,
}

/// First-person akimbo muzzles on the hands model (`CG_AddPlayerWeapon`: `tag_flash2` /
/// `tag_flash` of `parent`).
#[derive(Debug, Clone, Copy)]
pub(super) struct AkimboFlashes {
    /// Hands tag indices by fire hand (`[EV_FIRE_WEAPON, EV_FIRE_WEAPONB]`).
    pub(super) tags: [Option<usize>; 2],
    pub(super) nodes: [Entity; 2],
}

/// Hands tags of the first-person muzzle / brass ejection by fire hand
/// (`[EV_FIRE_WEAPON, EV_FIRE_WEAPONB]`, i.e. indexed by `cent->akimboFire`): akimbo pistols
/// flash `tag_flash2` and eject from `tag_brass2` on `EV_FIRE_WEAPON`; every other weapon ejects
/// from the hands' `tag_brass` (its flash rides the gun's own `tag_flash`).
#[must_use]
pub const fn first_person_hand_tags(akimbo: bool) -> ([&'static str; 2], [&'static str; 2]) {
    if akimbo {
        (["tag_flash2", "tag_flash"], ["tag_brass2", "tag_brass"])
    } else {
        (["tag_flash", "tag_flash"], ["tag_brass", "tag_brass"])
    }
}

/// `CG_MachineGunEjectBrass` first-person origin: the hands' brass tag origin pushed by
/// `firstPerson.ejectBrassOffset` along the view's forward / right / up (`view_axis` columns
/// are forward, left, up).
#[must_use]
pub fn first_person_brass_point(
    tag_origin: glam::Vec3,
    view_axis: glam::Mat3,
    offset: glam::Vec3,
) -> glam::Vec3 {
    tag_origin + view_axis.x_axis * offset.x - view_axis.y_axis * offset.y
        + view_axis.z_axis * offset.z
}

/// Built viewmodels kept (hidden) for quick weapon switches before the cache is flushed.
const MAX_CACHED_VIEWMODELS: usize = 24;

/// Cache key `(weapon, team, shader_variant)` where `shader_variant` is `0` (default),
/// `1` (`modModels[0]`), or `2` (`modModels[1]`).
pub(super) type ViewModelKey = (i32, i32, u8);

/// The spawned viewmodel and its animation state.
#[derive(Resource, Default)]
pub struct ViewModelRig {
    pub(super) root: Option<Entity>,
    pub(super) key: Option<ViewModelKey>,
    pub(super) content: Option<ViewModelContent>,
    /// Previously built viewmodels by `(weapon, team, shader_variant)`, hidden under the root
    ///: switching back re-shows it instead of rebuilding its meshes and materials.
    pub(super) cached: std::collections::HashMap<ViewModelKey, ViewModelContent>,
    pub(super) lerp: WeapLerpFrame,
    pub(super) fired_ms: Option<i32>,
    /// Spectated set-weapon `mountedWeaponAngles` initialized once from `snap.viewangles`.
    pub(super) spectated_mounted: Option<(i32, glam::Vec3)>,
    /// Prone-crawl 200 ms retraction/extension state.
    pub(super) prone_crawl: ProneCrawlTracker,
    /// VFS the content was built from (rebuilt on a new mount).
    pub(super) vfs_id: usize,
    /// [`TextureCache::epoch`] the content was built with (rebuilt after `vid_restart`).
    pub(super) texture_epoch: u32,
}

impl ViewModelRig {
    /// Despawns every built viewmodel (active and cached) and drops their models / materials.
    pub(super) fn despawn_content(&mut self, commands: &mut Commands) {
        if let Some(content) = self.content.take() {
            commands.entity(content.entity).despawn();
        }
        for (_, content) in self.cached.drain() {
            commands.entity(content.entity).despawn();
        }
        self.key = None;
    }

    /// Clears the active viewmodel rig when becoming unarmed: hides and detaches the
    /// active content into the cache and resets `key`, `lerp`, and `fired_ms`.
    pub(super) fn clear_active(
        &mut self,
        commands: &mut Commands,
        nodes: &mut Query<(&mut Transform, &mut Visibility)>,
    ) {
        if let (Some(old_key), Some(old)) = (self.key.take(), self.content.take()) {
            if let Ok((_, mut v)) = nodes.get_mut(old.entity) {
                v.set_if_neq(Visibility::Hidden);
            } else {
                commands.entity(old.entity).insert(Visibility::Hidden);
            }
            commands.entity(old.entity).remove::<ChildOf>();
            if self.cached.len() >= MAX_CACHED_VIEWMODELS {
                for (_, content) in self.cached.drain() {
                    commands.entity(content.entity).despawn();
                }
            }
            self.cached.insert(old_key, old);
        }
        self.key = None;
        self.lerp = WeapLerpFrame::default();
        self.fired_ms = None;
    }

    /// Despawns the built viewmodels and drops their models / materials (disconnect); the
    /// root entity is kept for the next session.
    pub(super) fn release(&mut self, commands: &mut Commands) {
        self.despawn_content(commands);
        *self = Self {
            root: self.root,
            ..Self::default()
        };
    }

    pub(super) fn hide(&self, vis: &mut Query<(&mut Transform, &mut Visibility)>) {
        if let Some(root) = self.root
            && let Ok((_, mut v)) = vis.get_mut(root)
        {
            v.set_if_neq(Visibility::Hidden);
        }
    }

    /// Makes `key` the active viewmodel: the current one is hidden and cached, a cached one is
    /// re-shown, otherwise a new one is built.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn switch_to(
        &mut self,
        commands: &mut Commands,
        nodes: &mut Query<(&mut Transform, &mut Visibility)>,
        cache: &mut WeaponAssetCache,
        ctx: &mut Q3ModelAssetCtx<'_>,
        vfs: &etgold_vfs::Vfs,
        key: ViewModelKey,
        fallback_model: &str,
    ) {
        let weapon_or_team_changed = self
            .key
            .is_none_or(|prev| prev.0 != key.0 || prev.1 != key.1);
        if let (Some(old_key), Some(old)) = (self.key, self.content.take()) {
            if let Ok((_, mut v)) = nodes.get_mut(old.entity) {
                v.set_if_neq(Visibility::Hidden);
            } else {
                commands.entity(old.entity).insert(Visibility::Hidden);
            }
            // Detach cached hidden weapon trees from the moving camera root so
            // `TransformSystems::Propagate` skips all ~12-20 hidden entities per cached weapon.
            commands.entity(old.entity).remove::<ChildOf>();
            if self.cached.len() >= MAX_CACHED_VIEWMODELS {
                for (_, content) in self.cached.drain() {
                    commands.entity(content.entity).despawn();
                }
            }
            self.cached.insert(old_key, old);
        }
        self.key = Some(key);
        if weapon_or_team_changed {
            self.lerp = WeapLerpFrame::default();
            self.fired_ms = None;
        }
        if let Some(content) = self.cached.remove(&key) {
            if let Some(root) = self.root {
                commands.entity(content.entity).insert(ChildOf(root));
            }
            if let Ok((_, mut v)) = nodes.get_mut(content.entity) {
                v.set_if_neq(Visibility::Inherited);
            }
            self.content = Some(content);
            return;
        }
        if key.0 == MOUNTED_TANK_MG42_KEY || key.0 == MOUNTED_TANK_BROWNING_KEY {
            let browning = key.0 == MOUNTED_TANK_BROWNING_KEY;
            self.content = self.build_mounted_tank_mg(commands, cache, ctx, vfs, browning);
            return;
        }
        let assets = cache.weapon(vfs, key.0);
        self.content = self.build(
            commands,
            cache,
            ctx,
            assets,
            fallback_model,
            key.0,
            key.1,
            key.2,
        );
    }

    pub(super) fn build_mounted_tank_mg(
        &mut self,
        commands: &mut Commands,
        cache: &mut WeaponAssetCache,
        ctx: &mut Q3ModelAssetCtx<'_>,
        vfs: &etgold_vfs::Vfs,
        browning: bool,
    ) -> Option<ViewModelContent> {
        let root = self.root?;
        let mut lit_materials = Vec::new();
        let content = commands
            .spawn((
                Name::new("ViewModelMountedTankMg"),
                Transform::IDENTITY,
                Visibility::Inherited,
                ChildOf(root),
            ))
            .id();
        let gun_node = commands
            .spawn((
                Name::new("ViewModelGun"),
                Transform::IDENTITY,
                Visibility::Inherited,
                ChildOf(content),
            ))
            .id();
        let gun_model = mounted_tank_mg_model_candidates(browning)
            .iter()
            .find_map(|path| cache.model(vfs, path));
        if let Some(model) = &gun_model {
            for (mesh, material) in md3_parts_q3(model, 0, None, ctx) {
                collect_lit_material(&material, ctx, &mut lit_materials);
                let child = material.spawn_child(
                    commands,
                    mesh.clone(),
                    Transform::IDENTITY,
                    gun_node,
                    false,
                    None,
                );
                commands.entity(child).insert(RenderLayers::layer(0));
                tag_model_deform_entity(commands, child, &mesh, ctx.material_animations);
            }
        }
        let flash_tag = gun_model
            .as_ref()
            .and_then(|m| m.interpolate_tag_pose("tag_flash", 0, 0, 0.0))
            .or(Some(TagPose {
                origin: MOUNTED_TANK_FALLBACK_FLASH,
                axis: glam::Mat3::IDENTITY,
            }));
        let assets = cache.weapon(
            vfs,
            if browning {
                WP_MOBILE_BROWNING
            } else {
                WP_MOBILE_MG42
            },
        );
        let flash_node = commands
            .spawn((
                Name::new("ViewModelFlash"),
                Transform::IDENTITY,
                Visibility::Hidden,
                ChildOf(gun_node),
            ))
            .id();
        let flash_model = assets
            .file
            .first_person
            .flash_model
            .as_deref()
            .and_then(|p| cache.model(vfs, p))
            .or_else(|| cache.model(vfs, "models/weapons2/machinegun/mg42_flash.md3"))
            .or_else(|| cache.model(vfs, "models/multiplayer/mg42/v_mg42_flash.md3"))
            .or_else(|| cache.model(vfs, "models/weapons2/mp40/f_mp40.md3"));
        if let Some(flash_model) = flash_model {
            for (mesh, material) in md3_parts_q3(&flash_model, 0, None, ctx) {
                let child = material.spawn_child(
                    commands,
                    mesh.clone(),
                    Transform::IDENTITY,
                    flash_node,
                    false,
                    None,
                );
                commands.entity(child).insert(RenderLayers::layer(0));
                tag_model_deform_entity(commands, child, &mesh, ctx.material_animations);
            }
        }
        let brass = Some(mounted_tank_mg_brass(&assets.file));
        Some(ViewModelContent {
            entity: content,
            assets,
            hands: None,
            hands_tag_weapon: None,
            gun_node,
            flash_tag,
            flash_node,
            akimbo: None,
            hands_tag_brass: [None, None],
            brass,
            rifle_grenade: None,
            satchel_det: None,
            parts: Vec::new(),
            lit_materials,
            last_lightgrid: None,
            last_heat_q: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn build(
        &mut self,
        commands: &mut Commands,
        cache: &mut WeaponAssetCache,
        ctx: &mut Q3ModelAssetCtx<'_>,
        assets: Arc<WeaponAssets>,
        fallback_model: &str,
        weapon: i32,
        team: i32,
        shader_variant: u8,
    ) -> Option<ViewModelContent> {
        let (Some(root), Some(vfs)) = (self.root, ctx.vfs) else {
            return None;
        };
        let mut lit_materials = Vec::new();

        let content = commands
            .spawn((
                Name::new("ViewModelContent"),
                Transform::IDENTITY,
                Visibility::Inherited,
                ChildOf(root),
            ))
            .id();
        let file = &assets.file;
        let fp = &file.first_person;

        let hands = file
            .hands_model
            .as_deref()
            .and_then(|p| cache.model(vfs, p))
            .map(|m| spawn_animated(commands, content, m, None, None, ctx, &mut lit_materials));
        let hands_tag = |name: &str| hands.as_ref().and_then(|h| h.model.find_tag_index(name));

        let gun_node = commands
            .spawn((
                Name::new("ViewModelGun"),
                Transform::IDENTITY,
                Visibility::Inherited,
                ChildOf(content),
            ))
            .id();
        let gun_path = fp
            .model
            .clone()
            .or_else(|| (!fallback_model.is_empty()).then(|| fallback_model.to_owned()));
        let gun_skin = third_person_skin(team, fp).and_then(|s| cache.skin(vfs, s));
        let gun_custom_shader = (weapon == WP_AMMO && shader_variant == 1)
            .then(|| file.mod_models[0].as_deref())
            .flatten();
        let gun_model = gun_path.as_deref().and_then(|p| cache.model(vfs, p));
        if let Some(model) = &gun_model {
            let parts: Vec<_> = if let Some(shader) = gun_custom_shader {
                let custom: Vec<_> =
                    md3_parts_q3_custom(model, 0, gun_skin.as_deref(), Some(shader), ctx)
                        .into_iter()
                        .map(|(_, mesh, material)| (mesh, material))
                        .collect();
                if custom.is_empty() {
                    md3_parts_q3(model, 0, gun_skin.as_deref(), ctx)
                } else {
                    custom
                }
            } else {
                md3_parts_q3(model, 0, gun_skin.as_deref(), ctx)
            };
            for (mesh, material) in parts {
                collect_lit_material(&material, ctx, &mut lit_materials);
                let child = material.spawn_child(
                    commands,
                    mesh.clone(),
                    Transform::IDENTITY,
                    gun_node,
                    false,
                    None,
                );
                commands.entity(child).insert(RenderLayers::layer(0));
                tag_model_deform_entity(commands, child, &mesh, ctx.material_animations);
            }
        }
        let flash_tag = gun_model
            .as_ref()
            .and_then(|m| m.interpolate_tag_pose("tag_flash", 0, 0, 0.0));
        if carries_scope_mods(weapon)
            && let Some(gun) = &gun_model
        {
            for (slot, tag_name) in mod_model_attachments(weapon) {
                let (Some(path), Some(tag)) = (
                    file.mod_models[slot].as_deref(),
                    gun.interpolate_tag_pose(tag_name, 0, 0, 0.0),
                ) else {
                    continue;
                };
                let Some(model) = cache.model(vfs, path) else {
                    continue;
                };
                let node = commands
                    .spawn((
                        Name::new(format!("ViewModelMod{slot}")),
                        tag_pose_to_bevy(&adjusted_mod_tag(tag, weapon, slot)),
                        Visibility::Inherited,
                        ChildOf(gun_node),
                    ))
                    .id();
                for (mesh, material) in md3_parts_q3(&model, 0, gun_skin.as_deref(), ctx) {
                    collect_lit_material(&material, ctx, &mut lit_materials);
                    let child = material.spawn_child(
                        commands,
                        mesh.clone(),
                        Transform::IDENTITY,
                        node,
                        false,
                        None,
                    );
                    commands.entity(child).insert(RenderLayers::layer(0));
                    tag_model_deform_entity(commands, child, &mesh, ctx.material_animations);
                }
            }
        }

        let flash_node = commands
            .spawn((
                Name::new("ViewModelFlash"),
                Transform::IDENTITY,
                Visibility::Hidden,
                ChildOf(gun_node),
            ))
            .id();
        if weapon_draws_muzzle_flash_model(weapon)
            && let Some(flash_model) = fp.flash_model.as_deref().and_then(|p| cache.model(vfs, p))
        {
            // Muzzle flashes route through Q3EnhancedMaterial (additive blend / animMap / tcMod)
            // and are intentionally excluded from `lit_materials` so they stay fullbright.
            let parts = md3_parts_q3(&flash_model, 0, None, ctx);
            for (mesh, material) in parts {
                let child = material.spawn_child(
                    commands,
                    mesh.clone(),
                    Transform::IDENTITY,
                    flash_node,
                    false,
                    None,
                );
                commands.entity(child).insert(RenderLayers::layer(0));
                tag_model_deform_entity(commands, child, &mesh, ctx.material_animations);
            }
        }

        // Akimbo flashes hang on the hands' `tag_flash` / `tag_flash2`, not the (tagless) gun.
        let is_akimbo = weapon_entry(weapon).attributes & ATTRIBUT_AKIMBO != 0;
        let (flash_tags, brass_tags) = first_person_hand_tags(is_akimbo);
        let akimbo = is_akimbo.then(|| {
            let nodes = [0, 1].map(|hand| {
                let node = commands
                    .spawn((
                        Name::new(format!("ViewModelFlash{hand}")),
                        Transform::IDENTITY,
                        Visibility::Hidden,
                        ChildOf(content),
                    ))
                    .id();
                if let Some(flash_model) =
                    fp.flash_model.as_deref().and_then(|p| cache.model(vfs, p))
                {
                    for (mesh, material) in md3_parts_q3(&flash_model, 0, None, ctx) {
                        let child = material.spawn_child(
                            commands,
                            mesh.clone(),
                            Transform::IDENTITY,
                            node,
                            false,
                            None,
                        );
                        commands.entity(child).insert(RenderLayers::layer(0));
                        tag_model_deform_entity(commands, child, &mesh, ctx.material_animations);
                    }
                }
                node
            });
            AkimboFlashes {
                tags: flash_tags.map(hands_tag),
                nodes,
            }
        });
        let hands_tag_brass = brass_tags.map(hands_tag);
        let brass = EjectBrassFunc::parse(file.eject_brass_func.as_deref()).map(|func| {
            (
                func,
                fp.eject_brass_offset
                    .map_or(glam::Vec3::ZERO, glam::Vec3::from),
            )
        });

        let rifle_grenade = if carries_rifle_grenade_mod(weapon)
            && let Some(path) = file.mod_models[0].as_deref()
            && let Some(model) = cache.model(vfs, path)
        {
            let node = commands
                .spawn((
                    Name::new("ViewModelRifleGrenade"),
                    Transform::IDENTITY,
                    Visibility::Hidden,
                    ChildOf(content),
                ))
                .id();
            for (mesh, material) in md3_parts_q3(&model, 0, gun_skin.as_deref(), ctx) {
                collect_lit_material(&material, ctx, &mut lit_materials);
                let child = material.spawn_child(
                    commands,
                    mesh.clone(),
                    Transform::IDENTITY,
                    node,
                    false,
                    None,
                );
                commands.entity(child).insert(RenderLayers::layer(0));
                tag_model_deform_entity(commands, child, &mesh, ctx.material_animations);
            }
            Some((hands_tag("tag_scope"), node))
        } else {
            None
        };

        let mut parts = Vec::new();
        let mut satchel_det = None;
        for part in &fp.parts {
            let Some(model) = cache.model(vfs, &part.model) else {
                continue;
            };
            let skin = select_team_skin(
                team,
                part.skin.as_deref(),
                part.axis_skin.as_deref(),
                part.allied_skin.as_deref(),
            )
            .and_then(|s| cache.skin(vfs, s));
            // `WP_MEDIC_SYRINGE` `W_PART_1` (`part.index == 0`): recovery (`modModels[1]`) or
            // First Aid Lv4 (`modModels[0]`) custom shader (`cg_weapons.c:2085-2095`).
            let part_custom_shader = (weapon == WP_MEDIC_SYRINGE && part.index == 0)
                .then(|| match shader_variant {
                    1 => file.mod_models[0].as_deref(),
                    2 => file.mod_models[1].as_deref(),
                    _ => None,
                })
                .flatten();
            let node = commands
                .spawn((
                    Name::new(format!("ViewModelPart{}", part.index)),
                    Transform::IDENTITY,
                    Visibility::Inherited,
                    ChildOf(content),
                ))
                .id();
            let anim = spawn_animated(
                commands,
                node,
                model,
                skin.as_deref(),
                part_custom_shader,
                ctx,
                &mut lit_materials,
            );
            // `WP_GARAND` part 5 is re-parented onto `tag_barrel4` (`cg_weapons.c:1982`).
            let part_hands_tag = if matches!(weapon, WP_GARAND | WP_GARAND_SCOPE) && part.index == 5
            {
                hands_tag("tag_barrel4").or_else(|| hands_tag(&part.tag))
            } else {
                hands_tag(&part.tag)
            };
            // Deployed mortar `W_PART_3` carries `tag_barrel4` / `tag_barrel5` for bipod legs
            // (`cg_weapons.c:2165-2171`).
            let mortar_leg_tags = if is_set_mortar(weapon) && part.index == 2 {
                [
                    anim.model.find_tag_index("tag_barrel4"),
                    anim.model.find_tag_index("tag_barrel5"),
                ]
            } else {
                [None, None]
            };
            // `WP_SATCHEL_DET` `W_PART_1` (`part.index == 0`): range lights and dial needle
            // (`cg_weapons.c:2099-2153`).
            if weapon == WP_SATCHEL_DET && part.index == 0 {
                let tag_rlight = anim.model.find_tag_index("tag_rlight");
                let tag_glight = anim.model.find_tag_index("tag_glight");
                let tag_needle = anim.model.find_tag_index("tag_needle");
                let light_model = file.mod_models[0]
                    .as_deref()
                    .and_then(|p| cache.model(vfs, p));
                let rlight_nodes = light_model.as_ref().map(|m| {
                    let in_node = spawn_static_mod_node(
                        commands,
                        node,
                        "SatchelDetRLightIn",
                        m,
                        file.mod_models[2].as_deref(),
                        ctx,
                        &mut lit_materials,
                    );
                    let out_node = spawn_static_mod_node(
                        commands,
                        node,
                        "SatchelDetRLightOut",
                        m,
                        file.mod_models[3].as_deref(),
                        ctx,
                        &mut lit_materials,
                    );
                    (in_node, out_node)
                });
                let glight_nodes = light_model.as_ref().map(|m| {
                    let in_node = spawn_static_mod_node(
                        commands,
                        node,
                        "SatchelDetGLightIn",
                        m,
                        file.mod_models[5].as_deref(),
                        ctx,
                        &mut lit_materials,
                    );
                    let out_node = spawn_static_mod_node(
                        commands,
                        node,
                        "SatchelDetGLightOut",
                        m,
                        file.mod_models[4].as_deref(),
                        ctx,
                        &mut lit_materials,
                    );
                    (in_node, out_node)
                });
                let needle_node = file.mod_models[1]
                    .as_deref()
                    .and_then(|p| cache.model(vfs, p))
                    .map(|m| {
                        spawn_static_mod_node(
                            commands,
                            node,
                            "SatchelDetNeedle",
                            &m,
                            file.mod_models[2].as_deref(),
                            ctx,
                            &mut lit_materials,
                        )
                    });
                satchel_det = Some(SatchelDetParts {
                    tag_rlight,
                    tag_glight,
                    tag_needle,
                    rlight_nodes,
                    glight_nodes,
                    needle_node,
                });
            }
            parts.push(PartRig {
                index: part.index,
                hands_tag: part_hands_tag,
                mortar_leg_tags,
                node,
                anim,
            });
        }
        Some(ViewModelContent {
            entity: content,
            hands_tag_weapon: hands_tag("tag_weapon"),
            hands,
            assets,
            gun_node,
            flash_tag,
            flash_node,
            akimbo,
            hands_tag_brass,
            brass,
            rifle_grenade,
            satchel_det,
            parts,
            lit_materials,
            last_lightgrid: None,
            last_heat_q: None,
        })
    }
}

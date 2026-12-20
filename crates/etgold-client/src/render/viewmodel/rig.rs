//! The spawned first-person viewmodel: CPU-animated hands / part models, the gun, flashes and
//! `modModels`, cached per `(weapon, team, shader_variant)`.

use bevy::prelude::*;
use std::sync::Arc;

use bevy::camera::visibility::RenderLayers;
use etgold_models::{Md3Model, SkinMapping, TagPose, WeapLerpFrame};
use etgold_physics::weapon::{ATTRIBUT_AKIMBO, WP_AMMO, WP_SATCHEL_DET};
use etgold_physics::weapon_entry;

use crate::bridge::world::FirstPersonViewModel;
use crate::render::models::{
    ModelMaterial, Q3ModelAssetCtx, evaluated_mesh_to_bevy_mesh_with_options, md3_parts_q3,
    md3_parts_q3_or_custom, model_material_q3, tag_model_deform_entity, tag_pose_to_bevy,
    update_bevy_mesh_positions_normals_in_place,
};
use crate::render::weapons::{
    EjectBrassFunc, WeaponAssetCache, WeaponAssets, select_team_skin, third_person_skin,
    weapon_draws_muzzle_flash_model,
};

use super::assets::{
    AkimboFlashes, AnimatedModel, MOUNTED_TANK_BROWNING_KEY, MOUNTED_TANK_MG42_KEY, PartRig,
    SatchelDetParts, ViewModelContent, ViewModelKey, ViewModelRig, WP_GARAND, WP_GARAND_SCOPE,
    WP_MEDIC_SYRINGE,
};
use super::pose::{
    adjusted_mod_tag, carries_rifle_grenade_mod, carries_scope_mods, first_person_hand_tags,
    is_set_mortar, mod_model_attachments, mounted_tank_mg_brass, mounted_tank_mg_model_candidates,
    mounted_tank_weapon,
};

/// Fallback muzzle pose (ET model space) when a mounted MG model has no `tag_flash`
/// (`v_mg42.md3`'s `tag_flash`).
const MOUNTED_TANK_FALLBACK_FLASH: glam::Vec3 = glam::Vec3::new(70.3, 1.1, -9.6);
/// `VectorMA(flash.origin, 22, flash.axis[0], flash.origin)`: the first-person mounted tank MG
/// flash sits 22 units past the gun's `tag_flash` (`cg_weapons.c:2925`).
const MOUNTED_TANK_FLASH_FORWARD: f32 = 22.0;
/// Built viewmodels kept (hidden) for quick weapon switches before the oldest is evicted.
const MAX_CACHED_VIEWMODELS: usize = 24;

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
pub(super) const VIEWMODEL_BACKLERP_STEPS: f32 = 12.0;

/// Fine sub-frame quantization for first-person viewmodel MD3 `backlerp` when Visual Lab
/// `r_expSmoothAnimations` is enabled (1024 substeps per keyframe gives continuous per-frame
/// updates on 144–360+ Hz displays while still skipping stationary/held frames).
pub(super) const SMOOTH_VIEWMODEL_BACKLERP_STEPS: f32 = 1024.0;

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

pub(super) fn spawn_animated(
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
        let mesh = ctx.meshes.add(evaluated_mesh_to_bevy_mesh_with_options(
            &eval,
            bevy::asset::RenderAssetUsages::MAIN_WORLD
                | bevy::asset::RenderAssetUsages::RENDER_WORLD,
            false,
            material.needs_tangents(ctx.materials, ctx.q3_materials),
        ));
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
pub(super) fn spawn_static_mod_node(
    commands: &mut Commands,
    parent: Entity,
    name: &'static str,
    model: &Md3Model,
    custom_shader: Option<&str>,
    ctx: &mut Q3ModelAssetCtx<'_>,
    lit_materials: &mut Vec<(ModelMaterial, Color)>,
) -> Entity {
    let node = spawn_node(commands, name, parent, Visibility::Hidden);
    let parts = md3_parts_q3_or_custom(model, 0, None, custom_shader, ctx);
    spawn_parts(commands, node, parts, ctx, Some(lit_materials));
    node
}

/// Spawns an empty named node under `parent`.
pub(super) fn spawn_node(
    commands: &mut Commands,
    name: impl Into<std::borrow::Cow<'static, str>>,
    parent: Entity,
    visibility: Visibility,
) -> Entity {
    commands
        .spawn((
            Name::new(name),
            Transform::IDENTITY,
            visibility,
            ChildOf(parent),
        ))
        .id()
}

/// Spawns static model parts under `parent` on render layer 0 (so multiview PIP tagging never
/// leaks first-person arms / weapons into PIPs). Lit surfaces are collected into
/// `lit_materials`; `None` keeps them fullbright (muzzle flashes).
pub(super) fn spawn_parts(
    commands: &mut Commands,
    parent: Entity,
    parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    ctx: &mut Q3ModelAssetCtx<'_>,
    mut lit_materials: Option<&mut Vec<(ModelMaterial, Color)>>,
) {
    for (mesh, material) in parts {
        if let Some(lit) = lit_materials.as_deref_mut() {
            collect_lit_material(&material, ctx, lit);
        }
        let child = material.spawn_child(
            commands,
            mesh.clone(),
            Transform::IDENTITY,
            parent,
            false,
            None,
        );
        commands.entity(child).insert(RenderLayers::layer(0));
        tag_model_deform_entity(commands, child, &mesh, ctx.material_animations);
    }
}

/// Spawns the root first-person viewmodel entity tagged with [`FirstPersonViewModel`] so
/// `With<FirstPersonViewModel>` / `Without<FirstPersonViewModel>` queries match in
/// `bridge::world` and `render::multiview`.
pub(super) fn spawn_viewmodel_root(commands: &mut Commands) -> Entity {
    commands
        .spawn((
            Name::new("FirstPersonViewModel"),
            FirstPersonViewModel,
            Transform::IDENTITY,
            Visibility::Hidden,
        ))
        .id()
}

impl ViewModelRig {
    /// Despawns every built viewmodel (active and cached) and drops their models / materials.
    pub(super) fn despawn_content(&mut self, commands: &mut Commands) {
        if let Some(content) = self.content.take() {
            commands.entity(content.entity).try_despawn();
        }
        for (_, content) in self.cached.drain(..) {
            commands.entity(content.entity).try_despawn();
        }
        self.key = None;
    }

    /// Hides the active content and moves it into the cache.
    fn stash_active(
        &mut self,
        commands: &mut Commands,
        nodes: &mut Query<(&mut Transform, &mut Visibility)>,
    ) {
        let (Some(old_key), Some(old)) = (self.key, self.content.take()) else {
            return;
        };
        if let Ok((_, mut v)) = nodes.get_mut(old.entity) {
            v.set_if_neq(Visibility::Hidden);
        } else {
            commands.entity(old.entity).insert(Visibility::Hidden);
        }
        // Detach cached hidden weapon trees from the moving camera root so
        // `TransformSystems::Propagate` skips all ~12-20 hidden entities per cached weapon.
        commands.entity(old.entity).remove::<ChildOf>();
        if self.cached.len() >= MAX_CACHED_VIEWMODELS
            && let Some((_, evicted)) = self.cached.pop_front()
        {
            commands.entity(evicted.entity).try_despawn();
        }
        self.cached.push_back((old_key, old));
    }

    /// Clears the active viewmodel rig when becoming unarmed: stashes the active content and
    /// resets `key`, `lerp`, and `fired_ms`.
    pub(super) fn clear_active(
        &mut self,
        commands: &mut Commands,
        nodes: &mut Query<(&mut Transform, &mut Visibility)>,
    ) {
        self.stash_active(commands, nodes);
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
        // Take the requested rig first so a hit at capacity never evicts another rig.
        let cached = self
            .cached
            .iter()
            .position(|(k, _)| *k == key)
            .and_then(|index| self.cached.remove(index));
        self.stash_active(commands, nodes);
        self.key = Some(key);
        if weapon_or_team_changed {
            self.lerp = WeapLerpFrame::default();
            self.fired_ms = None;
        }
        if let Some((_, content)) = cached {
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

    fn build_mounted_tank_mg(
        &mut self,
        commands: &mut Commands,
        cache: &mut WeaponAssetCache,
        ctx: &mut Q3ModelAssetCtx<'_>,
        vfs: &etgold_vfs::Vfs,
        browning: bool,
    ) -> Option<ViewModelContent> {
        let root = self.root?;
        let mut lit_materials = Vec::new();
        let content = spawn_node(
            commands,
            "ViewModelMountedTankMg",
            root,
            Visibility::Inherited,
        );
        let gun_node = spawn_node(commands, "ViewModelGun", content, Visibility::Inherited);
        let gun_model = mounted_tank_mg_model_candidates(browning)
            .iter()
            .find_map(|path| cache.model(vfs, path));
        if let Some(model) = &gun_model {
            let parts = md3_parts_q3(model, 0, None, ctx);
            spawn_parts(commands, gun_node, parts, ctx, Some(&mut lit_materials));
        }
        let flash_tag = gun_model
            .as_ref()
            .and_then(|m| m.interpolate_tag_pose("tag_flash", 0, 0, 0.0))
            .or(Some(TagPose {
                origin: MOUNTED_TANK_FALLBACK_FLASH,
                axis: glam::Mat3::IDENTITY,
            }))
            .map(|tag| TagPose {
                origin: tag.origin + tag.axis.x_axis * MOUNTED_TANK_FLASH_FORWARD,
                axis: tag.axis,
            });
        let assets = cache.weapon(vfs, mounted_tank_weapon(browning));
        let flash_node = spawn_node(commands, "ViewModelFlash", gun_node, Visibility::Hidden);
        // `cgs.media.mg42muzzleflash` (`cg_weapons.c:2918`), not the handheld `.weap` flash.
        let flash_model = cache
            .model(vfs, "models/weapons2/machinegun/mg42_flash.md3")
            .or_else(|| {
                assets
                    .file
                    .first_person
                    .flash_model
                    .as_deref()
                    .and_then(|p| cache.model(vfs, p))
            })
            .or_else(|| cache.model(vfs, "models/multiplayer/mg42/v_mg42_flash.md3"))
            .or_else(|| cache.model(vfs, "models/weapons2/mp40/f_mp40.md3"));
        let has_flash_model = flash_model.is_some();
        if let Some(flash_model) = flash_model {
            let parts = md3_parts_q3(&flash_model, 0, None, ctx);
            spawn_parts(commands, flash_node, parts, ctx, None);
        }
        // `CG_PositionRotatedEntityOnTag(&brass, handRefEnt, "tag_brass")` + 6 along its forward
        // (`browning/tankmounted.md3` has no `tag_brass`: the gun origin).
        let mounted_brass = Some(
            gun_model
                .as_ref()
                .and_then(|m| m.interpolate_tag_pose("tag_brass", 0, 0, 0.0))
                .map_or(glam::Vec3::new(6.0, 0.0, 0.0), |t| {
                    t.origin + t.axis.x_axis * 6.0
                }),
        );
        let brass = Some((mounted_tank_mg_brass(&assets.file).0, glam::Vec3::ZERO));
        Some(ViewModelContent {
            entity: content,
            assets,
            hands: None,
            hands_tag_weapon: None,
            gun_node,
            rifle_bounds: None,
            flash_tag,
            flash_node,
            has_flash_model,
            akimbo: None,
            hands_tag_brass: [None, None],
            mounted_brass,
            brass,
            rifle_grenade: None,
            satchel_det: None,
            parts: Vec::new(),
            lit_materials,
            last_lightgrid: None,
            last_heat_q: None,
            last_muzzle_dlight_q: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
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
        let content = spawn_node(commands, "ViewModelContent", root, Visibility::Inherited);
        let file = &assets.file;
        let fp = &file.first_person;

        let hands = file
            .hands_model
            .as_deref()
            .and_then(|p| cache.model(vfs, p))
            .map(|m| spawn_animated(commands, content, m, None, None, ctx, &mut lit_materials));
        let hands_tag = |name: &str| hands.as_ref().and_then(|h| h.model.find_tag_index(name));

        let gun_node = spawn_node(commands, "ViewModelGun", content, Visibility::Inherited);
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
            let skin = gun_skin.as_deref();
            let parts = md3_parts_q3_or_custom(model, 0, skin, gun_custom_shader, ctx);
            spawn_parts(commands, gun_node, parts, ctx, Some(&mut lit_materials));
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
                let parts = md3_parts_q3(&model, 0, gun_skin.as_deref(), ctx);
                spawn_parts(commands, node, parts, ctx, Some(&mut lit_materials));
            }
        }

        let flash_node = spawn_node(commands, "ViewModelFlash", gun_node, Visibility::Hidden);
        // Muzzle flashes stay fullbright (additive blend / animMap / tcMod, no lightgrid).
        let flash_model = weapon_draws_muzzle_flash_model(weapon)
            .then(|| fp.flash_model.as_deref().and_then(|p| cache.model(vfs, p)))
            .flatten();
        let has_flash_model = flash_model.is_some();
        if let Some(flash_model) = &flash_model {
            let parts = md3_parts_q3(flash_model, 0, None, ctx);
            spawn_parts(commands, flash_node, parts, ctx, None);
        }

        // Akimbo flashes hang on the hands' `tag_flash` / `tag_flash2`, not the (tagless) gun.
        let is_akimbo = weapon_entry(weapon).attributes & ATTRIBUT_AKIMBO != 0;
        let (flash_tags, brass_tags) = first_person_hand_tags(is_akimbo);
        let akimbo = is_akimbo.then(|| {
            let nodes = [0, 1].map(|hand| {
                let name = format!("ViewModelFlash{hand}");
                let node = spawn_node(commands, name, content, Visibility::Hidden);
                if let Some(flash_model) = &flash_model {
                    let parts = md3_parts_q3(flash_model, 0, None, ctx);
                    spawn_parts(commands, node, parts, ctx, None);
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
            let node = spawn_node(
                commands,
                "ViewModelRifleGrenade",
                content,
                Visibility::Hidden,
            );
            let parts = md3_parts_q3(&model, 0, gun_skin.as_deref(), ctx);
            spawn_parts(commands, node, parts, ctx, Some(&mut lit_materials));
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
            let name = format!("ViewModelPart{}", part.index);
            let node = spawn_node(commands, name, content, Visibility::Inherited);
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
            rifle_bounds: gun_model
                .as_deref()
                .and_then(|model| cache.rifle_bounds(weapon, model)),
            flash_tag,
            flash_node,
            has_flash_model,
            akimbo,
            hands_tag_brass,
            mounted_brass: None,
            brass,
            rifle_grenade,
            satchel_det,
            parts,
            lit_materials,
            last_lightgrid: None,
            last_heat_q: None,
            last_muzzle_dlight_q: None,
        })
    }
}

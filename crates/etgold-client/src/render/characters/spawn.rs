//! Spawning character rigs (`.mdm` body, head, `md3_*` accessories, rank badge) and their
//! dynamically lit materials.

use bevy::prelude::*;
use etgold_models::animscript::{cond, movetype};
use etgold_models::{AccessoryKind, AnimConditions, BodyPart, LoadedCharacter, skin_surface};

use crate::render::lighting::LightgridLit;
use crate::render::material::{
    Q3_FLAG_BAKED_LIGHT, Q3_FLAG_ET_GAMMA_LIGHT, Q3_FLAG_FULLBRIGHT, Q3_FLAG_IS_EMISSIVE,
    Q3_FLAG_IS_GLASS, Q3_FLAG_IS_WATER, Q3_FLAG_VERTEX_LIGHT, Q3_META_ALLOW_POM,
    Q3_META_IS_DYNAMIC_MODEL, Q3EnhancedMaterial,
};
use crate::render::models::{
    ModelMaterial, Q3ModelAssetCtx, evaluated_mesh_to_bevy_mesh, model_material_q3,
    plain_model_material,
};
use crate::render::presets::VisualPreset;
use crate::render::seasonal_hat::{SANTA_HAT_MATERIAL_KEY, SeasonalHatPiece, hat_fit_transform};
use crate::ui::vfs_assets::rank_icon_path;

use super::{
    AttachKind, CharacterAnimState, CharacterCache, CharacterPreview, CharacterRig, GIB_TAG_NAMES,
    LeanInput, RigAttachment, RigSurface,
};

/// Shader path for a player's 3D rank badge accessory (`AccessoryKind::Rank`, `rankicons[rank]`).
/// Returns `None` for rank 0 (privates wear no insignia).
#[must_use]
pub fn rank_badge_shader(rank: u8) -> Option<String> {
    rank_icon_path(rank)
}

/// Spawns an attachment node under `pivot` with shared template materials; lit parts follow
/// the lightgrid sampled once at the character root. Only the head casts shadows: rank
/// badges and `md3_*` accessories are too small to matter in the shadow cascades.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_attachment(
    commands: &mut Commands,
    pivot: Entity,
    parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    kind: AttachKind,
    shadow_caster: bool,
    headshot_hides: bool,
    ctx: &Q3ModelAssetCtx<'_>,
    out: &mut Vec<RigAttachment>,
) {
    spawn_attachment_at(
        commands,
        pivot,
        parts,
        Transform::IDENTITY,
        kind,
        shadow_caster,
        headshot_hides,
        ctx,
        out,
    );
}

/// [`spawn_attachment`] with every part placed at `local` inside the attachment node.
#[allow(clippy::too_many_arguments)]
fn spawn_attachment_at(
    commands: &mut Commands,
    pivot: Entity,
    parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    local: Transform,
    kind: AttachKind,
    shadow_caster: bool,
    headshot_hides: bool,
    ctx: &Q3ModelAssetCtx<'_>,
    out: &mut Vec<RigAttachment>,
) {
    if parts.is_empty() {
        return;
    }
    let entity = commands
        .spawn((Transform::IDENTITY, Visibility::Inherited, ChildOf(pivot)))
        .id();
    for (mesh, material) in parts {
        let lit = material.receives_lightgrid(ctx.materials, ctx.q3_materials);
        material.spawn_lightgrid_child(commands, mesh, local, entity, shadow_caster, lit);
    }
    out.push(RigAttachment {
        entity,
        kind,
        headshot_hides,
    });
}

/// Shared per-team material of the player capsule drawn when a character cannot be loaded
/// (`team_key` e.g. `"axis"`): one cached [`plain_model_material`] per team, lit by a
/// [`LightgridLit`] on the capsule (or its root) like every other model surface.
pub fn player_capsule_material(
    ctx: &mut Q3ModelAssetCtx<'_>,
    team_key: &str,
    base_color: Color,
) -> ModelMaterial {
    plain_model_material(
        ctx,
        &format!("*player_capsule/{team_key}"),
        StandardMaterial {
            base_color,
            perceptual_roughness: 0.8,
            ..default()
        },
    )
}

/// Shared lightgrid-lit material of the seasonal Santa hat (#22).
fn santa_hat_material(
    ctx: &mut Q3ModelAssetCtx<'_>,
    texture: Option<Handle<Image>>,
) -> ModelMaterial {
    plain_model_material(
        ctx,
        SANTA_HAT_MATERIAL_KEY,
        StandardMaterial {
            base_color: if texture.is_some() {
                Color::WHITE
            } else {
                Color::srgb(0.75, 0.05, 0.06)
            },
            base_color_texture: texture,
            perceptual_roughness: 0.9,
            double_sided: true,
            cull_mode: None,
            ..default()
        },
    )
}

/// Ensures a character surface material (body `.mdm`, head `.md3`, accessories, rank badge) is
/// dynamically lit and eligible for BSP lightgrid modulation.
///
/// Scripted model shaders that omit `rgbGen` (or declare `rgbGen identity` / `blendFunc blend`
/// without `rgbGen lightingDiffuse`, e.g. character skins or rank badges) are otherwise classified
/// as fullbright/unlit by `lighting_model`, which skips `LightgridTemplate` and leaves characters
/// glowing flat/unlit. Additive and explicitly emissive surfaces stay unlit.
pub(super) fn ensure_character_material_lit(
    material: &ModelMaterial,
    std_mats: &mut Assets<StandardMaterial>,
    q3_mats: &mut Assets<Q3EnhancedMaterial>,
    classic: bool,
) {
    match material {
        ModelMaterial::Standard(h) => {
            if let Some(mat) = std_mats.get(h)
                && mat.alpha_mode != AlphaMode::Add
            {
                let target_reflectance = if classic {
                    0.0
                } else {
                    mat.reflectance.min(0.35)
                };
                if (mat.unlit || (mat.reflectance - target_reflectance).abs() > 1e-4)
                    && let Some(mut mat) = std_mats.get_mut(h)
                {
                    mat.unlit = false;
                    mat.reflectance = target_reflectance;
                }
            }
        }
        ModelMaterial::Enhanced(h) => {
            if let Some(mat) = q3_mats.get(h) {
                let flags = mat.extension.params.flags;
                let additive_or_emissive =
                    mat.base.alpha_mode == AlphaMode::Add || (flags & Q3_FLAG_IS_EMISSIVE) != 0;
                let non_lit_flags = Q3_FLAG_FULLBRIGHT
                    | Q3_FLAG_VERTEX_LIGHT
                    | Q3_FLAG_BAKED_LIGHT
                    | Q3_FLAG_ET_GAMMA_LIGHT;
                let needs_lit_fix =
                    !additive_or_emissive && (mat.base.unlit || (flags & non_lit_flags) != 0);
                let meta = mat.extension.params.exp_info.z;
                let missing_dyn = (meta & Q3_META_IS_DYNAMIC_MODEL) == 0;
                let has_pom = (meta & Q3_META_ALLOW_POM) != 0;
                let is_glass_or_water = (flags & (Q3_FLAG_IS_WATER | Q3_FLAG_IS_GLASS)) != 0;
                let target_reflectance = if classic {
                    0.0
                } else {
                    mat.base.reflectance.min(0.35)
                };
                let needs_reflectance_fix = !additive_or_emissive
                    && !is_glass_or_water
                    && (mat.base.reflectance - target_reflectance).abs() > 1e-4;
                if (needs_lit_fix || missing_dyn || has_pom || needs_reflectance_fix)
                    && let Some(mut mat) = q3_mats.get_mut(h)
                {
                    mat.extension.params.exp_info.z |= Q3_META_IS_DYNAMIC_MODEL;
                    mat.extension.params.exp_info.z &= !Q3_META_ALLOW_POM;
                    if needs_lit_fix {
                        mat.base.unlit = false;
                        mat.extension.params.flags &= !non_lit_flags;
                    }
                    if needs_reflectance_fix {
                        mat.base.reflectance = target_reflectance;
                    }
                }
            }
        }
    }
}

/// Resolves a character surface shader through [`model_material_q3`] and normalises it for
/// dynamic lightgrid lighting.
pub(super) fn character_surface_material(
    ctx: &mut Q3ModelAssetCtx<'_>,
    shader: &str,
) -> Option<ModelMaterial> {
    let material = model_material_q3(ctx, shader)?;
    let classic = ctx.settings.preset == VisualPreset::Classic;
    ensure_character_material_lit(&material, ctx.materials, ctx.q3_materials, classic);
    Some(material)
}

/// Pair shared frame-0 MD3 meshes from `cache` with shared template materials: each surface's
/// `skin` shader, or `shader_override` on every surface (`AccessoryKind::Rank` badges).
pub(super) fn cached_md3_parts(
    model: &etgold_models::Md3Model,
    skin: Option<&etgold_models::SkinMapping>,
    shader_override: Option<&str>,
    cache: &mut CharacterCache,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Vec<(Handle<Mesh>, ModelMaterial)> {
    let shared_meshes = cache.static_md3_meshes(model, ctx.meshes);
    let mut parts = Vec::with_capacity(shared_meshes.len());
    for (idx, mesh) in shared_meshes {
        let Some(material) = shader_override
            .or_else(|| model.resolve_shader(*idx, skin))
            .and_then(|shader| character_surface_material(ctx, shader))
        else {
            continue;
        };
        parts.push((mesh.clone(), material));
    }
    parts
}

/// Spawn a skeletal character for `char_path` under `root` and insert [`CharacterAnimState`] +
/// [`CharacterRig`] on `root`. Returns `false` (spawning nothing) when the character cannot be
/// loaded, so the caller can keep its placeholder.
///
/// `undressed` (`ET_CORPSE` with `time2 == 1`) draws the `.char`'s `undressedCorpseModel` /
/// skin without any `md3_*` accessory ("looted corpses dont have any accessories").
#[allow(clippy::too_many_arguments)]
pub fn spawn_player_character(
    commands: &mut Commands,
    ctx: &mut Q3ModelAssetCtx<'_>,
    cache: &mut CharacterCache,
    root: Entity,
    char_path: &str,
    client_num: i32,
    rank: u8,
    undressed: bool,
) -> bool {
    let Some(vfs) = ctx.vfs else {
        return false;
    };
    let Some(character) = cache.get_or_load(vfs, char_path) else {
        return false;
    };
    let Some(skeleton) = character.reference_skeleton() else {
        return false;
    };
    let Ok(pose) = skeleton.evaluate_pose(0, 0, 0.0, 0, 0, 0.0, glam::Vec3::ZERO) else {
        return false;
    };

    let pivot = commands
        .spawn((
            Name::new("CharacterPivot"),
            Transform::IDENTITY,
            Visibility::Inherited,
            ChildOf(root),
        ))
        .id();

    let undressed = undressed && character.undressed_corpse.is_some();
    let (body_mesh, body_skin) = match &character.undressed_corpse {
        Some((mesh, skin)) if undressed => (mesh, skin.as_ref()),
        _ => (&character.mesh, character.skin.as_ref()),
    };
    let mut surfaces = Vec::new();
    for (idx, surface) in body_mesh.surfaces.iter().enumerate() {
        let shader = body_skin
            .and_then(|s| s.get(&surface.name))
            .unwrap_or(surface.shader.as_str());
        let Some(material) = character_surface_material(ctx, shader) else {
            continue;
        };
        let Ok(eval) = skin_surface(surface, &pose) else {
            continue;
        };
        let mesh = ctx.meshes.add(evaluated_mesh_to_bevy_mesh(&eval));
        let lit = material.receives_lightgrid(ctx.materials, ctx.q3_materials);
        let surface_entity = material.spawn_lightgrid_child(
            commands,
            mesh.clone(),
            Transform::IDENTITY,
            pivot,
            true,
            lit,
        );
        // Skinned MDM surfaces mutate in place every animated pose; attach a generous static
        // bounding box + `NoAutoAabb` so Bevy doesn't recompute AABBs on every skinning upload.
        commands.entity(surface_entity).insert((
            bevy::camera::primitives::Aabb::from_min_max(
                Vec3::new(-48.0, -48.0, -48.0),
                Vec3::new(48.0, 64.0, 48.0),
            ),
            bevy::camera::visibility::NoAutoAabb,
        ));
        surfaces.push(RigSurface {
            index: idx,
            entity: surface_entity,
            mesh,
            lod_verts: surface.vertices.len(),
        });
    }
    if surfaces.is_empty() {
        commands.entity(pivot).despawn();
        return false;
    }

    let mut attachments = Vec::new();
    let mut head_mouth = None;
    if let Some((head, head_skin)) = &character.head {
        head_mouth = head.interpolate_tag_pose("tag_mouth", 0, 0, 0.0);
        let parts = cached_md3_parts(head, head_skin.as_ref(), None, cache, ctx);
        spawn_attachment(
            commands,
            pivot,
            parts,
            AttachKind::Head,
            true,
            false,
            ctx,
            &mut attachments,
        );
    }
    let accessories: &[etgold_models::CharacterAccessory] = if undressed {
        &[]
    } else {
        &character.accessories
    };
    // The Santa hat (#22) and its fit to this character's `ACC_HAT`; while worn, the helmet's
    // rank badge is hidden (it would float above the hat).
    let santa = cache
        .seasonal_hat
        .clone()
        .filter(|_| head_mouth.is_some())
        .and_then(|hat| {
            let helmet = accessories.iter().find(|a| a.kind == AccessoryKind::Hat)?;
            Some((hat, hat_fit_transform(&helmet.model)?))
        });
    let mut seasonal_hat = None;
    for acc in accessories {
        if acc.kind == AccessoryKind::Rank && santa.is_some() {
            continue;
        }
        if acc.kind == AccessoryKind::Hat
            && let Some((hat, fit)) = santa.clone()
        {
            let material = santa_hat_material(ctx, hat.texture.clone());
            let lit = material.receives_lightgrid(ctx.materials, ctx.q3_materials);
            seasonal_hat = Some(SeasonalHatPiece {
                mesh: hat.mesh.clone(),
                material: material.clone(),
                scale: fit.scale,
                lit,
            });
            spawn_attachment_at(
                commands,
                pivot,
                vec![(hat.mesh, material)],
                fit,
                AttachKind::HeadAccessory,
                false,
                true,
                ctx,
                &mut attachments,
            );
            continue;
        }
        // `ACC_HAT` / `ACC_RANK` are skipped once `EF_HEADSHOT` knocked the helmet off.
        let headshot_hides = matches!(acc.kind, AccessoryKind::Hat | AccessoryKind::Rank);
        if acc.kind == AccessoryKind::Rank {
            let Some(shader) = rank_badge_shader(rank) else {
                continue;
            };
            let kind = if head_mouth.is_some() {
                AttachKind::HeadAccessory
            } else {
                AttachKind::Head
            };
            let parts = cached_md3_parts(&acc.model, None, Some(&shader), cache, ctx);
            spawn_attachment(
                commands,
                pivot,
                parts,
                kind,
                false,
                headshot_hides,
                ctx,
                &mut attachments,
            );
            continue;
        }
        let kind = if acc.kind.on_head() {
            if head_mouth.is_none() {
                continue;
            }
            AttachKind::HeadAccessory
        } else {
            let Some(tag_idx) = character.find_tag_index(acc.kind.tag()) else {
                continue;
            };
            AttachKind::Body(tag_idx)
        };
        let parts = cached_md3_parts(&acc.model, acc.skin.as_ref(), None, cache, ctx);
        spawn_attachment(
            commands,
            pivot,
            parts,
            kind,
            false,
            headshot_hides,
            ctx,
            &mut attachments,
        );
    }

    let weapon_slot = commands
        .spawn((
            Name::new("tag_weapon"),
            Transform::IDENTITY,
            Visibility::Inherited,
            ChildOf(pivot),
        ))
        .id();
    let weapon_slot2 = commands
        .spawn((
            Name::new("tag_weapon2"),
            Transform::IDENTITY,
            Visibility::Inherited,
            ChildOf(pivot),
        ))
        .id();

    let head_tag_idx = body_mesh.find_tag_index("tag_head");
    let weapon_tag_idx = body_mesh.find_tag_index("tag_weapon");
    let weapon_tag2_idx = body_mesh.find_tag_index("tag_weapon2");
    let gib_tag_indices = GIB_TAG_NAMES.map(|name| body_mesh.find_tag_index(name));
    let last_gib_tags =
        gib_tag_indices.map(|idx| idx.and_then(|i| body_mesh.evaluate_tag_pose_by_index(i, &pose)));
    let last_head_tag_base =
        head_tag_idx.and_then(|idx| body_mesh.evaluate_tag_pose_by_index(idx, &pose));

    commands.entity(root).insert((
        // One lightgrid sample per character, shared by every lit surface and attachment.
        LightgridLit::new(),
        CharacterAnimState::new(char_path, client_num),
        CharacterRig {
            character,
            pivot,
            weapon_slot,
            weapon_slot2,
            undressed,
            seasonal_hat,
            surfaces,
            attachments,
            last_headshot: None,
            head_mouth,
            head_tag_idx,
            weapon_tag_idx,
            weapon_tag2_idx,
            gib_tag_indices,
            last_pose: None,
            last_head_tag_base,
            last_gib_tags,
            last_legs_axis: glam::Mat3::IDENTITY,
            last_legs_angles_q: None,
            last_head_rel: glam::Vec3::ZERO,
            last_head_rel_q: None,
        },
    ));
    true
}

/// Client number of preview rigs: matches no server entity (muzzle anchors, shooters).
pub const PREVIEW_CLIENT_NUM: i32 = -1;

/// `BG_AnimScriptAnimation(ANIM_MT_IDLE)` for a standing body holding `weapon`:
/// `(legs, torso)` animation indices (`0` when the script has none).
#[must_use]
pub(super) fn preview_idle_animations(character: &LoadedCharacter, weapon: i32) -> (i32, i32) {
    let Some(script) = &character.script else {
        return (0, 0);
    };
    let mut conds = AnimConditions::default();
    conds.set(cond::WEAPON, weapon);
    let Some(command) = script.script_animation(&conds, 0, movetype::IDLE, 0) else {
        return (0, 0);
    };
    let (mut legs, mut torso) = (0, 0);
    for part in command.parts.iter().flatten() {
        let index = i32::try_from(part.anim_index).unwrap_or(0);
        match part.body_part {
            BodyPart::Legs => legs = index,
            BodyPart::Torso => torso = index,
            BodyPart::Both => (legs, torso) = (index, index),
        }
    }
    (legs, torso)
}

/// Spawns an idle preview body (`CG_DrawPlayer`-style limbo character) for `char_path`
/// under `root`, holding `weapon` in `team`'s uniform. It is lit by the preview's own lights
/// (no lightgrid sample) and skinned as [`CharacterPreview`]. Returns `false` when the
/// character cannot be loaded.
#[allow(clippy::too_many_arguments)]
pub fn spawn_character_preview(
    commands: &mut Commands,
    ctx: &mut Q3ModelAssetCtx<'_>,
    cache: &mut CharacterCache,
    root: Entity,
    char_path: &str,
    rank: u8,
    team: i32,
    weapon: i32,
) -> bool {
    if !spawn_player_character(
        commands,
        ctx,
        cache,
        root,
        char_path,
        PREVIEW_CLIENT_NUM,
        rank,
        false,
    ) {
        return false;
    }
    let (legs, torso) = ctx
        .vfs
        .and_then(|vfs| cache.get_or_load(vfs, char_path))
        .map_or((0, 0), |c| preview_idle_animations(&c, weapon));
    let mut state = CharacterAnimState::new(char_path, PREVIEW_CLIENT_NUM);
    state.set_entity_state(
        legs,
        torso,
        glam::Vec3::ZERO,
        0.0,
        0,
        weapon,
        glam::Vec3::ZERO,
    );
    state.set_presentation(team, false, LeanInput::None);
    commands
        .entity(root)
        .insert((state, CharacterPreview))
        .remove::<LightgridLit>();
    true
}

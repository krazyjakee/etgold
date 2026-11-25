//! Bevy 0.20 bridge for `.md3` props/weapons and `.mdm`/`.mdx` skeletal characters (Issues #24, #25).
//!
//! Converts native id Tech 3 Z-up [`EvaluatedMesh`] and [`TagTransform`] outputs from
//! `etgold-models` into Bevy Y-up [`Mesh`] and [`Transform`] instances so characters,
//! weapons, heads, helmets, and backpacks cast real-time CSM shadows and sample the BSP lightgrid.

use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use etgold_models::{EvaluatedMesh, MdmModel, MdxSkeleton, TagTransform, evaluate_tag, skin_surface};

use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};

/// Convert a Z-up [`EvaluatedMesh`] from `etgold-models` into a Bevy Y-up [`Mesh`].
#[must_use]
pub fn evaluated_mesh_to_bevy_mesh(eval: &EvaluatedMesh) -> Mesh {
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );

    let positions: Vec<[f32; 3]> = eval
        .positions
        .iter()
        .map(|&p| et_to_bevy_pos(p).to_array())
        .collect();
    let normals: Vec<[f32; 3]> = eval
        .normals
        .iter()
        .map(|&n| et_to_bevy_normal(n).normalize_or_zero().to_array())
        .collect();
    let uvs: Vec<[f32; 2]> = eval.uvs.iter().map(|&uv| [uv.x, uv.y]).collect();

    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh.insert_indices(Indices::U32(eval.indices.clone()));
    mesh
}

/// Convert an id Tech 3 Z-up [`TagTransform`] into a Bevy Y-up [`Transform`].
#[must_use]
pub fn tag_transform_to_bevy(tag: &TagTransform) -> Transform {
    let translation = et_to_bevy_pos(tag.origin);
    // Transform the 3 basis columns from ET Z-up to Bevy Y-up:
    // ET forward (+X), left (+Y), up (+Z) -> Bevy basis columns.
    let col_x = et_to_bevy_normal(tag.axis.x_axis).normalize_or_zero();
    let col_y = et_to_bevy_normal(tag.axis.z_axis).normalize_or_zero();
    let col_z = -et_to_bevy_normal(tag.axis.y_axis).normalize_or_zero();
    let rot_mat = Mat3::from_cols(col_x, col_y, col_z);
    Transform {
        translation,
        rotation: Quat::from_mat3(&rot_mat).normalize(),
        scale: Vec3::ONE,
    }
}

/// Component attached to animated `.mdm` + `.mdx` soldier entities in Bevy.
#[derive(Component, Debug)]
pub struct SkeletalCharacter {
    /// Server entity index (`0..1024`).
    pub entity_num: u16,
    /// Shared `.mdm` skinned mesh definition.
    pub mesh_model: std::sync::Arc<MdmModel>,
    /// Shared `.mdx` skeletal animation hierarchy.
    pub skeleton: std::sync::Arc<MdxSkeleton>,
    /// Surface index within `mesh_model` rendered by this entity.
    pub surface_index: usize,
    /// Lower-body animation frame interpolation state.
    pub legs_old_frame: usize,
    pub legs_frame: usize,
    pub legs_backlerp: f32,
    /// Upper-body animation frame interpolation state.
    pub torso_old_frame: usize,
    pub torso_frame: usize,
    pub torso_backlerp: f32,
    /// Additional torso pitch/yaw/roll aim offset in degrees.
    pub torso_angles_offset: glam::Vec3,
    /// Cached evaluated tag transforms (`tag_weapon`, `tag_head`, `tag_torso`, etc.).
    pub evaluated_tags: Vec<TagTransform>,
}

/// Marker linking an attached `.md3` child entity (head, helmet, weapon, backpack) to a parent tag.
#[derive(Component, Debug, Clone)]
pub struct TagAttachment {
    /// Parent entity holding a [`SkeletalCharacter`] component.
    pub parent: Entity,
    /// Tag name (e.g., `"tag_weapon"`, `"tag_head"`, `"tag_torso"`).
    pub tag_name: String,
}

/// Evaluates `.mdx` leg/torso bone poses, updates `.mdm` skinned meshes, and resolves tag sockets.
pub fn update_skeletal_characters_system(
    mut meshes: ResMut<Assets<Mesh>>,
    mut characters: Query<(&mut SkeletalCharacter, &Mesh3d)>,
    mut attachments: Query<(&TagAttachment, &mut Transform)>,
) {
    for (mut character, mesh_handle) in &mut characters {
        let Ok(pose) = character.skeleton.evaluate_pose(
            character.legs_old_frame,
            character.legs_frame,
            character.legs_backlerp,
            character.torso_old_frame,
            character.torso_frame,
            character.torso_backlerp,
            character.torso_angles_offset,
        ) else {
            continue;
        };

        if let Some(surface) = character.mesh_model.surfaces.get(character.surface_index)
            && let Ok(eval) = skin_surface(surface, &pose)
            && let Some(bevy_mesh) = meshes.get_mut(&mesh_handle.0)
        {
            *bevy_mesh = evaluated_mesh_to_bevy_mesh(&eval);
        }

        character.evaluated_tags.clear();
        for tag in &character.mesh_model.tags {
            if let Ok(tf) = evaluate_tag(tag, &pose) {
                character.evaluated_tags.push(tf);
            }
        }
    }

    for (attachment, mut transform) in &mut attachments {
        if let Ok((character, _)) = characters.get(attachment.parent)
            && let Some(tag) = character
                .evaluated_tags
                .iter()
                .find(|t| t.name.eq_ignore_ascii_case(&attachment.tag_name))
        {
            *transform = tag_transform_to_bevy(tag);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_evaluated_mesh_zup_to_bevy_yup() {
        let eval = EvaluatedMesh {
            surface_name: "test".to_string(),
            shader: "textures/test".to_string(),
            positions: vec![
                glam::Vec3::new(10.0, 20.0, 30.0),
                glam::Vec3::new(0.0, 1.0, 0.0),
                glam::Vec3::new(0.0, 0.0, 1.0),
            ],
            normals: vec![glam::Vec3::Z; 3],
            uvs: vec![glam::Vec2::ZERO; 3],
            indices: vec![0, 1, 2],
        };
        let mesh = evaluated_mesh_to_bevy_mesh(&eval);
        assert_eq!(mesh.count_vertices(), 3);
    }

    #[test]
    fn identity_tag_converts_to_unit_transform() {
        let tag = TagTransform {
            name: "tag_weapon".to_string(),
            origin: glam::Vec3::new(1.0, 2.0, 3.0),
            axis: glam::Mat3::IDENTITY,
        };
        let tf = tag_transform_to_bevy(&tag);
        assert!((tf.translation - Vec3::new(1.0, 3.0, -2.0)).length() < 1e-5);
        assert!(tf.rotation.is_normalized());
    }
}

//! Opel Blitz cab interior for the stock `blitzbody.md3` shell.
//!
//! The stock body is a single outward-facing skin with no interior, so intact trucks add the
//! authored `blitz_cab_interior.glb` (painted-steel liner with the glass cut out, dashboard and
//! gauges, raked steering column and wheel, pedals, gear/handbrake levers, door furniture and a
//! buttoned leather bench seat; source + Blender build script in
//! `crates/etgold-client/assets/vehicles/blitz_cab_interior/`). Stock W:ET textures are
//! referenced by VFS path through the Q3 material pipeline; only original textures are embedded.
//! Wrecks get an inward liner of the crushed shell instead.

use std::collections::HashMap;

use bevy::prelude::*;
use etgold_models::{EvaluatedMesh, GlbLimits, GlbScene};

use super::assets::{BLITZ_CENTER_OFFSET_ET, StockSurfacePart};
use crate::render::egw_world::stock::q3_material_skin;
use crate::render::models::{
    ModelMaterial, Q3ModelAssetCtx, evaluated_static_mesh_to_bevy_mesh, glb_parts_q3,
};

/// VFS path that, when a mounted pack provides it, overrides the built-in cab interior.
const BLITZ_CAB_INTERIOR_VFS_PATH: &str = "models/vehicles/blitz_cab_interior.glb";

/// Built-in cab interior, authored in the truck's centered hull space (id Tech 3 Z-up).
const BLITZ_CAB_INTERIOR_GLB: &[u8] =
    include_bytes!("../../../assets/vehicles/blitz_cab_interior/blitz_cab_interior.glb");

/// Build an inward-facing liner from the wrecked `blitzbody_damaged.MD3`'s outward-only `Cab`
/// surface so looking through its shattered windows never reveals backface-culled roof, rear wall,
/// or door shells (the crushed wreck shell no longer fits the intact interior model).
pub(super) fn build_blitz_cab_liner(cab_eval: &EvaluatedMesh) -> Option<EvaluatedMesh> {
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut indices = Vec::new();
    let mut remap: HashMap<u32, u32> = HashMap::new();

    for &[i0, i1, i2] in cab_eval.indices.as_chunks::<3>().0 {
        let (Some(&p0), Some(&p1), Some(&p2)) = (
            cab_eval.positions.get(i0 as usize),
            cab_eval.positions.get(i1 as usize),
            cab_eval.positions.get(i2 as usize),
        ) else {
            continue;
        };
        let centroid_centered = (p0 + p1 + p2) * (1.0 / 3.0) + BLITZ_CENTER_OFFSET_ET;
        // Restrict to the cab enclosure (`x = 24..86`, `z >= 26`) so hood/fenders stay single-sided.
        if !(24.0..=86.0).contains(&centroid_centered.x) || centroid_centered.z < 26.0 {
            continue;
        }
        let mut out_tri = [0u32; 3];
        for (slot, &orig_idx) in [i0, i2, i1].iter().enumerate() {
            let new_idx = *remap.entry(orig_idx).or_insert_with(|| {
                let idx = positions.len() as u32;
                let pos = cab_eval.positions[orig_idx as usize];
                let out_n = cab_eval
                    .normals
                    .get(orig_idx as usize)
                    .copied()
                    .unwrap_or(glam::Vec3::Z)
                    .normalize_or_zero();
                let in_n = -out_n;
                // Inset slightly inside the outer painted metal shell to prevent Z-fighting.
                positions.push(pos + in_n * 0.35);
                normals.push(in_n);
                uvs.push(
                    cab_eval
                        .uvs
                        .get(orig_idx as usize)
                        .copied()
                        .unwrap_or(glam::Vec2::ZERO),
                );
                idx
            });
            out_tri[slot] = new_idx;
        }
        indices.extend_from_slice(&out_tri);
    }

    if indices.is_empty() {
        return None;
    }
    Some(EvaluatedMesh {
        positions,
        normals,
        uvs,
        indices,
    })
}

/// Parse the cab interior (VFS override first, else the built-in asset) into id Tech 3 axes.
fn load_blitz_cab_interior_scene(vfs: Option<&etgold_vfs::Vfs>) -> Option<GlbScene> {
    let limits = GlbLimits::runtime_prop();
    let parse = |bytes: &[u8], source: &str| match GlbScene::from_bytes(bytes, &limits) {
        Ok(scene) => Some(scene),
        Err(err) => {
            tracing::warn!(%source, %err, "failed to parse Opel Blitz cab interior glb");
            None
        }
    };
    let mut scene = vfs
        .and_then(|vfs| vfs.read_bytes(BLITZ_CAB_INTERIOR_VFS_PATH).ok())
        .and_then(|bytes| parse(&bytes, BLITZ_CAB_INTERIOR_VFS_PATH))
        .or_else(|| parse(BLITZ_CAB_INTERIOR_GLB, "built-in"))?;
    scene.convert_to_id_tech_axes();
    Some(scene)
}

/// Append the Opel Blitz cab interior to `hull_parts` (in `blitzbody.md3` local space): the
/// `blitz_cab_interior.glb` model on intact trucks, or a charred inward liner of the crushed
/// shell (`cab_liner_eval`) on wrecks.
pub(super) fn append_blitz_cab_interior(
    hull_parts: &mut Vec<StockSurfacePart>,
    cab_liner_eval: Option<&EvaluatedMesh>,
    destroyed: bool,
    ctx: &mut Q3ModelAssetCtx<'_>,
) {
    if destroyed {
        let Some(liner) = cab_liner_eval else {
            return;
        };
        let charred = ModelMaterial::Standard(ctx.materials.add(StandardMaterial {
            base_color: Color::srgb(0.06, 0.06, 0.055),
            perceptual_roughness: 0.95,
            metallic: 0.05,
            ..default()
        }));
        hull_parts.push(StockSurfacePart {
            mesh: ctx
                .meshes
                .add(evaluated_static_mesh_to_bevy_mesh(liner, false)),
            material: charred,
            track_anim: None,
            casts_shadow: false,
        });
        return;
    }

    let Some(mut scene) = load_blitz_cab_interior_scene(ctx.vfs) else {
        return;
    };
    // Centered hull space -> `blitzbody.md3` local space (origin at the rear bumper).
    for prim in &mut scene.primitives {
        for p in &mut prim.positions {
            *p -= BLITZ_CENTER_OFFSET_ET;
        }
    }
    let skin = q3_material_skin(&scene);
    for (mesh, material) in glb_parts_q3(&scene, skin.as_ref(), None, ctx) {
        hull_parts.push(StockSurfacePart {
            mesh,
            material,
            track_anim: None,
            casts_shadow: false,
        });
    }
}

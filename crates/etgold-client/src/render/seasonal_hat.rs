//! Seasonal Santa hats (#22): while the Christmas theme may show model swaps
//! ([`SeasonalTheme::model_swaps_allowed`]), every player's `ACC_HAT` accessory (helmet, cap) is
//! drawn as a Santa hat, and a headshot knocks the Santa hat off instead of the helmet.
//!
//! The hat is a small embedded prop from Polygonal Mind's "LOWP - Christmas - CC0 Asset Pack"
//! (see `assets/seasonal/CREDITS.md`), baked by the out-of-repo `make_santa_hat.py`. The GLB is
//! already in Bevy accessory space (authored in id Tech 3 axes before the glTF Y-up export): the
//! brim is centred on the origin at height 0 with a diameter of 1, and the tip falls backwards.
//! Each character's hat is fitted to the bounds of the helmet it replaces, so it works for any
//! character model or mod.

use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use etgold_models::Md3Model;
use tracing::warn;

use crate::render::characters::CharacterCache;
use crate::render::coords::et_to_bevy_pos;
use crate::render::models::ModelMaterial;
use crate::vfx::seasonal::SeasonalTheme;

/// The baked Santa hat (`make_santa_hat.py` output contract, see the module docs).
pub const SANTA_HAT_GLB: &[u8] = include_bytes!("../../assets/seasonal/santa_hat.glb");
/// Material template key shared by every Santa hat.
pub const SANTA_HAT_MATERIAL_KEY: &str = "*seasonal/santa_hat";
/// How far below the replaced helmet's top the brim sits, as a fraction of the helmet's width.
/// Measured from the top because helmets reach down over the ears and neck by varying amounts.
/// Puts the brim just above the brow on the stock helmets and caps.
pub const HAT_BRIM_BELOW_TOP: f32 = 0.47;
/// Brim diameter relative to the replaced helmet's widest horizontal extent.
pub const HAT_WIDTH_FACTOR: f32 = 1.15;
/// Extra vertical stretch so the (rather flat) hat clears the top of the head.
pub const HAT_HEIGHT_STRETCH: f32 = 1.6;
/// Helmets narrower or wider than this (units) are not fitted (broken or exotic models).
const HAT_FIT_WIDTH_RANGE: (f32, f32) = (2.0, 64.0);
/// Upper bound on an embedded prop's vertex count (the largest, the sleigh, has a few thousand).
const MAX_HAT_VERTICES: usize = 1 << 14;

/// Triangle mesh and RGBA8 base-colour texture parsed from an embedded prop GLB.
#[derive(Debug, Clone, PartialEq)]
pub struct PropGeometry {
    /// Bevy accessory-space positions.
    pub positions: Vec<[f32; 3]>,
    /// Unit normals (one per position).
    pub normals: Vec<[f32; 3]>,
    /// Texture coordinates (one per position).
    pub uvs: Vec<[f32; 2]>,
    /// Counter-clockwise triangle list.
    pub indices: Vec<u32>,
    /// `(width, height, rgba8)` base-colour texture, if the GLB has one.
    pub texture: Option<(u32, u32, Vec<u8>)>,
}

/// Parses the first primitive of a binary glTF (`.glb`) prop into a [`PropGeometry`].
///
/// # Errors
/// A description of what is missing or malformed.
pub fn parse_prop_glb(bytes: &[u8]) -> Result<PropGeometry, String> {
    let gltf = gltf::Gltf::from_slice(bytes).map_err(|e| e.to_string())?;
    let blob = gltf.blob.as_deref().ok_or("no BIN chunk")?;
    let primitive = gltf
        .meshes()
        .next()
        .and_then(|m| m.primitives().next())
        .ok_or("no mesh primitive")?;
    if primitive.mode() != gltf::mesh::Mode::Triangles {
        return Err("primitive is not a triangle list".to_owned());
    }
    let reader = primitive.reader(|buffer| match buffer.source() {
        gltf::buffer::Source::Bin => Some(blob),
        gltf::buffer::Source::Uri(_) => None,
    });
    let positions: Vec<[f32; 3]> = reader.read_positions().ok_or("no positions")?.collect();
    let count = positions.len();
    if count == 0 || count > MAX_HAT_VERTICES {
        return Err(format!("{count} vertices"));
    }
    if positions.iter().flatten().any(|v| !v.is_finite()) {
        return Err("non-finite position".to_owned());
    }
    let normals: Vec<[f32; 3]> = reader.read_normals().ok_or("no normals")?.collect();
    let uvs: Vec<[f32; 2]> = reader
        .read_tex_coords(0)
        .map_or_else(|| vec![[0.0; 2]; count], |t| t.into_f32().collect());
    let indices: Vec<u32> = reader
        .read_indices()
        .map_or_else(|| (0..count as u32).collect(), |i| i.into_u32().collect());
    if normals.len() != count
        || uvs.len() != count
        || !indices.len().is_multiple_of(3)
        || indices.iter().any(|&i| i as usize >= count)
    {
        return Err("inconsistent vertex attributes or indices".to_owned());
    }
    let texture = primitive
        .material()
        .pbr_metallic_roughness()
        .base_color_texture()
        .and_then(|info| match info.texture().source().source() {
            gltf::image::Source::View { view, .. } => {
                let start = view.offset();
                blob.get(start..start.checked_add(view.length())?)
            }
            gltf::image::Source::Uri { .. } => None,
        })
        .map(|png| image::load_from_memory(png).map_err(|e| e.to_string()))
        .transpose()?
        .map(|img| {
            let rgba = img.to_rgba8();
            (rgba.width(), rgba.height(), rgba.into_raw())
        });
    Ok(PropGeometry {
        positions,
        normals,
        uvs,
        indices,
        texture,
    })
}

/// GPU handles of an embedded seasonal prop (Santa hat, presents, ...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropHandles {
    /// Prop mesh in Bevy model space (unit footprint at the origin).
    pub mesh: Handle<Mesh>,
    /// Base-colour texture (`None`: plain red).
    pub texture: Option<Handle<Image>>,
}

/// The Santa hat a spawned character wears, kept on its [`CharacterRig`] so a headshot can
/// knock this hat off instead of the stock helmet.
///
/// [`CharacterRig`]: crate::render::characters::CharacterRig
#[derive(Debug, Clone)]
pub struct SeasonalHatPiece {
    /// Hat mesh (brim diameter 1).
    pub mesh: Handle<Mesh>,
    /// Shared hat material.
    pub material: ModelMaterial,
    /// Scale fitting it to the helmet it replaced.
    pub scale: Vec3,
    /// Whether the material samples the lightgrid.
    pub lit: bool,
}

/// The loaded Santa hat (absent if the embedded GLB failed to parse).
#[derive(Resource, Debug, Clone)]
pub struct SantaHatAsset(pub PropHandles);

/// Builds the Bevy mesh for `geo` (white vertex colours, like every model surface, so it shares
/// the `q3_enhanced` pipelines).
#[must_use]
pub fn prop_mesh(geo: &PropGeometry) -> Mesh {
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, geo.positions.clone());
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, geo.normals.clone());
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, geo.uvs.clone());
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_COLOR,
        vec![[1.0_f32; 4]; geo.positions.len()],
    );
    mesh.insert_indices(Indices::U32(geo.indices.clone()));
    mesh
}

/// `Startup`: parses the embedded hat into [`SantaHatAsset`] (logs and skips on failure).
pub fn init_santa_hat_asset(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
) {
    match parse_prop_glb(SANTA_HAT_GLB) {
        Ok(geo) => {
            commands.insert_resource(SantaHatAsset(upload_prop(&geo, &mut meshes, &mut images)))
        }
        Err(err) => warn!(%err, "embedded Santa hat failed to load; seasonal hats disabled"),
    }
}

/// Uploads a parsed prop's mesh and texture.
pub fn upload_prop(
    geo: &PropGeometry,
    meshes: &mut Assets<Mesh>,
    images: &mut Assets<Image>,
) -> PropHandles {
    let texture = geo.texture.as_ref().map(|(width, height, rgba)| {
        images.add(Image::new(
            Extent3d {
                width: *width,
                height: *height,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            rgba.clone(),
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::RENDER_WORLD,
        ))
    });
    PropHandles {
        mesh: meshes.add(prop_mesh(geo)),
        texture,
    }
}

/// Frame-0 vertex bounds of `model` (id Tech 3 Z-up), or `None` if it has no finite vertices.
#[must_use]
pub fn md3_frame0_bounds(model: &Md3Model) -> Option<(glam::Vec3, glam::Vec3)> {
    let (mut lo, mut hi) = (glam::Vec3::splat(f32::MAX), glam::Vec3::splat(f32::MIN));
    for surface in &model.surfaces {
        for v in surface.frame_vertices(0).unwrap_or_default() {
            let p = v.position();
            lo = lo.min(p);
            hi = hi.max(p);
        }
    }
    ((hi - lo).is_finite() && hi.cmpge(lo).all()).then_some((lo, hi))
}

/// Bevy accessory-space transform placing the unit Santa hat over `helmet` (frame 0): centred on
/// its footprint, brim [`HAT_BRIM_BELOW_TOP`] × its width below its top, brim diameter
/// [`HAT_WIDTH_FACTOR`] × its width, stretched [`HAT_HEIGHT_STRETCH`] × upwards. `None` for
/// empty or implausible bounds.
#[must_use]
pub fn hat_fit_transform(helmet: &Md3Model) -> Option<Transform> {
    let (lo, hi) = md3_frame0_bounds(helmet)?;
    let size = hi - lo;
    let width = size.x.max(size.y);
    if !size.is_finite()
        || size.z <= 0.0
        || !(HAT_FIT_WIDTH_RANGE.0..=HAT_FIT_WIDTH_RANGE.1).contains(&width)
    {
        return None;
    }
    let base = glam::Vec3::new(
        (lo.x + hi.x) * 0.5,
        (lo.y + hi.y) * 0.5,
        (hi.z - width * HAT_BRIM_BELOW_TOP).max(lo.z),
    );
    let s = width * HAT_WIDTH_FACTOR;
    // Bevy Y is up.
    Some(
        Transform::from_translation(et_to_bevy_pos(base)).with_scale(Vec3::new(
            s,
            s * HAT_HEIGHT_STRETCH,
            s,
        )),
    )
}

/// `PostUpdate` (before the live entity sync): hands the Santa hat to the [`CharacterCache`]
/// while seasonal model swaps are allowed, and despawns the live characters whenever that
/// changes so they are rebuilt with (or without) it.
pub fn sync_seasonal_hats_system(
    mut commands: Commands,
    theme: Res<SeasonalTheme>,
    hat: Option<Res<SantaHatAsset>>,
    cache: Option<ResMut<CharacterCache>>,
    world: Option<ResMut<crate::bridge::world::LiveWorld>>,
) {
    let Some(mut cache) = cache else {
        return;
    };
    let wanted = theme
        .model_swaps_allowed
        .then(|| hat.map(|h| h.0.clone()))
        .flatten();
    if cache.seasonal_hat() == wanted.as_ref() {
        return;
    }
    cache.set_seasonal_hat(wanted);
    if let Some(mut world) = world {
        world.despawn_characters(&mut commands);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_hat_matches_the_bake_contract() {
        let geo = parse_prop_glb(SANTA_HAT_GLB).expect("embedded hat parses");
        assert!(geo.texture.is_some(), "hat is textured");
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for p in &geo.positions {
            lo = lo.min(Vec3::from_array(*p));
            hi = hi.max(Vec3::from_array(*p));
        }
        // Bevy Y-up: the brim sits at height 0 and the hat rises above it.
        assert!(lo.y.abs() < 1e-3, "brim at height 0, got {lo}");
        assert!(hi.y > 0.3);
        // Brim diameter ~1 across (Bevy Z = -ET Y); the tip falls back (-X).
        assert!((0.8..=1.2).contains(&(hi.z - lo.z)), "{lo} {hi}");
        assert!(lo.x < -0.6 && hi.x < 0.7, "{lo} {hi}");
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_prop_glb(b"not a glb").is_err());
    }
}

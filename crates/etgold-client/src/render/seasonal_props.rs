//! Seasonal world props (#23 / #24 / #25): while the Christmas theme may show model swaps
//! ([`SeasonalTheme::model_swaps_allowed`]), stock world models are drawn as festive props fitted to
//! their bounds:
//!
//! | Stock model | Prop |
//! | --- | --- |
//! | medkits (`medpack`, `medpack_pickup`) | red present |
//! | ammo packs (`ammopack`, `ammopack_pickup`) | stocking |
//! | hand grenades (`grenade1`, `pineapple`) | snow globe |
//! | dynamite | gold present |
//! | landmine | blue striped present |
//! | satchel charge | sack |
//! | smoke grenade, airstrike marker canister | candy cane |
//! | airstrike bombs (`etl_plane/bomb`) | red present |
//! | airstrike planes (`junker88`, `b-25`) | reindeer sleigh |
//!
//! Held (first-person and third-person) weapons are never swapped. The props are small embedded
//! GLBs baked by the out-of-repo `build_props.sh` (see `assets/seasonal/CREDITS.md`): forward
//! +X, centred on their footprint, floor at height 0, widest horizontal extent 1.

use std::collections::HashMap;
use std::sync::Arc;

use bevy::prelude::*;
use etgold_models::Md3Model;
use tracing::warn;

use crate::render::coords::et_to_bevy_pos;
use crate::render::lighting::LightgridLit;
use crate::render::models::{ModelMaterial, Q3ModelAssetCtx, plain_model_material};
use crate::render::seasonal_hat::{PropHandles, md3_frame0_bounds, parse_prop_glb, upload_prop};
use crate::vfx::seasonal::SeasonalTheme;

/// A festive prop standing in for a stock world model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SeasonalProp {
    /// Red present with a gold ribbon.
    Present,
    /// Gold chequered present.
    PresentGold,
    /// Blue striped present.
    PresentBlue,
    /// Christmas stocking.
    Stocking,
    /// Striped gift sack.
    Sack,
    /// Snow globe.
    SnowGlobe,
    /// Candy cane.
    CandyCane,
    /// Two reindeer pulling a sled piled with presents.
    Sleigh,
}

/// Stock model paths (lowercase, `/`-separated, no extension) and the prop replacing each.
const SWAPS: &[(&str, SeasonalProp)] = &[
    ("models/multiplayer/medpack/medpack", SeasonalProp::Present),
    (
        "models/multiplayer/medpack/medpack_pickup",
        SeasonalProp::Present,
    ),
    (
        "models/multiplayer/ammopack/ammopack",
        SeasonalProp::Stocking,
    ),
    (
        "models/multiplayer/ammopack/ammopack_pickup",
        SeasonalProp::Stocking,
    ),
    ("models/ammo/grenade1", SeasonalProp::SnowGlobe),
    ("models/weapons2/grenade/pineapple", SeasonalProp::SnowGlobe),
    (
        "models/multiplayer/dynamite/dynamite",
        SeasonalProp::PresentGold,
    ),
    (
        "models/multiplayer/landmine/landmine",
        SeasonalProp::PresentBlue,
    ),
    (
        "models/multiplayer/satchel/satchel_world",
        SeasonalProp::Sack,
    ),
    (
        "models/multiplayer/smokebomb/smokebomb",
        SeasonalProp::CandyCane,
    ),
    (
        "models/multiplayer/smokegrenade/smokegrenade",
        SeasonalProp::CandyCane,
    ),
    ("models/mapobjects/etl_plane/bomb", SeasonalProp::Present),
    ("models/mapobjects/etl_plane/junker88", SeasonalProp::Sleigh),
    ("models/mapobjects/etl_plane/b-25", SeasonalProp::Sleigh),
];

impl SeasonalProp {
    /// Every prop.
    pub const ALL: [Self; 8] = [
        Self::Present,
        Self::PresentGold,
        Self::PresentBlue,
        Self::Stocking,
        Self::Sack,
        Self::SnowGlobe,
        Self::CandyCane,
        Self::Sleigh,
    ];

    /// The embedded GLB.
    const fn glb(self) -> &'static [u8] {
        match self {
            Self::Present => include_bytes!("../../assets/seasonal/props/present.glb"),
            Self::PresentGold => include_bytes!("../../assets/seasonal/props/present_gold.glb"),
            Self::PresentBlue => include_bytes!("../../assets/seasonal/props/present_blue.glb"),
            Self::Stocking => include_bytes!("../../assets/seasonal/props/stocking.glb"),
            Self::Sack => include_bytes!("../../assets/seasonal/props/sack.glb"),
            Self::SnowGlobe => include_bytes!("../../assets/seasonal/props/snowglobe.glb"),
            Self::CandyCane => include_bytes!("../../assets/seasonal/props/candy_cane.glb"),
            Self::Sleigh => include_bytes!("../../assets/seasonal/props/sleigh.glb"),
        }
    }

    /// Shared material template key.
    const fn material_key(self) -> &'static str {
        match self {
            Self::Present => "*seasonal/present",
            Self::PresentGold => "*seasonal/present_gold",
            Self::PresentBlue => "*seasonal/present_blue",
            Self::Stocking => "*seasonal/stocking",
            Self::Sack => "*seasonal/sack",
            Self::SnowGlobe => "*seasonal/snowglobe",
            Self::CandyCane => "*seasonal/candy_cane",
            Self::Sleigh => "*seasonal/sleigh",
        }
    }

    /// Footprint relative to the stock model's widest horizontal extent. Small props are drawn
    /// well above the stock size so they read at a distance; the stocking (twice as tall as it is
    /// wide) and the sleigh (already as wide as the plane's wingspan) keep the stock footprint.
    const fn size_factor(self) -> f32 {
        match self {
            Self::SnowGlobe => 2.4,
            Self::CandyCane => 2.2,
            Self::PresentGold | Self::Sack => 1.8,
            Self::Present | Self::PresentBlue => 1.6,
            Self::Sleigh | Self::Stocking => 1.0,
        }
    }

    /// The prop replacing the stock model at `path` (any case, `\` or `/`, any extension).
    #[must_use]
    pub fn for_model_path(path: &str) -> Option<Self> {
        let path = path.trim();
        let stem = path.rsplit_once('.').map_or(path, |(stem, ext)| {
            if ext.contains(['/', '\\']) {
                path
            } else {
                stem
            }
        });
        SWAPS.iter().find_map(|(stock, prop)| {
            (stem.len() == stock.len()
                && stem
                    .bytes()
                    .zip(stock.bytes())
                    .all(|(a, b)| a.to_ascii_lowercase() == b || (a == b'\\' && b == b'/')))
            .then_some(*prop)
        })
    }
}

/// Uploaded seasonal props (only those whose GLB parsed).
#[derive(Debug, Default)]
pub struct SeasonalPropSet {
    props: HashMap<SeasonalProp, PropHandles>,
}

impl SeasonalPropSet {
    /// GPU handles of `prop`, if it loaded.
    #[must_use]
    pub fn get(&self, prop: SeasonalProp) -> Option<&PropHandles> {
        self.props.get(&prop)
    }
}

/// The loaded seasonal props.
#[derive(Resource, Debug, Clone)]
pub struct SeasonalPropAssets(pub Arc<SeasonalPropSet>);

/// `Startup`: parses and uploads every embedded prop (logs and skips any that fail).
pub fn init_seasonal_prop_assets(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
) {
    let mut props = HashMap::new();
    for prop in SeasonalProp::ALL {
        match parse_prop_glb(prop.glb()) {
            Ok(geo) => {
                props.insert(prop, upload_prop(&geo, &mut meshes, &mut images));
            }
            Err(err) => warn!(?prop, %err, "embedded seasonal prop failed to load"),
        }
    }
    commands.insert_resource(SeasonalPropAssets(Arc::new(SeasonalPropSet { props })));
}

/// Bevy model-space transform placing `prop` over `stock` (frame 0): centred on its footprint,
/// standing on its lowest point, footprint [`SeasonalProp::size_factor`] × its widest horizontal
/// extent. `None` for empty or implausible bounds.
#[must_use]
pub fn prop_fit_transform(stock: &Md3Model, prop: SeasonalProp) -> Option<Transform> {
    let (lo, hi) = md3_frame0_bounds(stock)?;
    let size = hi - lo;
    let width = size.x.max(size.y);
    if !(0.25..=8192.0).contains(&width) {
        return None;
    }
    let base = glam::Vec3::new((lo.x + hi.x) * 0.5, (lo.y + hi.y) * 0.5, lo.z);
    Some(
        Transform::from_translation(et_to_bevy_pos(base))
            .with_scale(Vec3::splat(width * prop.size_factor())),
    )
}

/// Shared lightgrid-lit material of `prop`.
fn prop_material(
    ctx: &mut Q3ModelAssetCtx<'_>,
    prop: SeasonalProp,
    texture: Option<Handle<Image>>,
) -> ModelMaterial {
    plain_model_material(
        ctx,
        prop.material_key(),
        StandardMaterial {
            base_color: if texture.is_some() {
                Color::WHITE
            } else {
                Color::srgb(0.75, 0.05, 0.06)
            },
            base_color_texture: texture,
            perceptual_roughness: 0.85,
            double_sided: true,
            cull_mode: None,
            ..default()
        },
    )
}

/// Spawns `prop` under `root` at `local` (model space). Returns `false` if it did not load.
pub fn spawn_seasonal_prop(
    commands: &mut Commands,
    ctx: &mut Q3ModelAssetCtx<'_>,
    root: Entity,
    set: &SeasonalPropSet,
    prop: SeasonalProp,
    local: Transform,
    shadow_caster: bool,
) -> bool {
    let Some(handles) = set.get(prop) else {
        return false;
    };
    let material = prop_material(ctx, prop, handles.texture.clone());
    let lit = material.receives_lightgrid(ctx.materials, ctx.q3_materials);
    material.spawn_lightgrid_child(
        commands,
        handles.mesh.clone(),
        local,
        root,
        shadow_caster,
        lit,
    );
    if lit {
        commands.entity(root).insert(LightgridLit::new());
    }
    true
}

/// `PostUpdate` (before the live entity sync): hands the props to the live world while seasonal
/// model swaps are allowed; the live world respawns swappable entities when that changes.
pub fn sync_seasonal_props_system(
    mut commands: Commands,
    theme: Res<SeasonalTheme>,
    props: Option<Res<SeasonalPropAssets>>,
    world: Option<ResMut<crate::bridge::world::LiveWorld>>,
) {
    let Some(mut world) = world else {
        return;
    };
    let wanted = theme
        .model_swaps_allowed
        .then(|| props.map(|p| Arc::clone(&p.0)))
        .flatten();
    world.set_seasonal_props(wanted, &mut commands);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_embedded_prop_parses_and_is_normalised() {
        for prop in SeasonalProp::ALL {
            let geo = parse_prop_glb(prop.glb()).unwrap_or_else(|e| panic!("{prop:?}: {e}"));
            assert!(geo.texture.is_some(), "{prop:?} is textured");
            let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
            for p in &geo.positions {
                lo = lo.min(Vec3::from_array(*p));
                hi = hi.max(Vec3::from_array(*p));
            }
            // Bevy Y-up: floor at 0, widest horizontal (X / Z) extent 1, centred.
            assert!(lo.y.abs() < 1e-3, "{prop:?} floor {lo}");
            let width = (hi.x - lo.x).max(hi.z - lo.z);
            assert!((width - 1.0).abs() < 1e-3, "{prop:?} width {width}");
            assert!(
                (hi.x + lo.x).abs() < 1e-3 && (hi.z + lo.z).abs() < 1e-3,
                "{prop:?}"
            );
        }
    }

    #[test]
    fn stock_paths_map_to_props_regardless_of_case_slashes_and_extension() {
        assert_eq!(
            SeasonalProp::for_model_path("models/multiplayer/medpack/medpack_pickup.md3"),
            Some(SeasonalProp::Present)
        );
        assert_eq!(
            SeasonalProp::for_model_path("Models\\Ammo\\Grenade1.MDC"),
            Some(SeasonalProp::SnowGlobe)
        );
        assert_eq!(
            SeasonalProp::for_model_path("models/mapobjects/etl_plane/b-25.md3"),
            Some(SeasonalProp::Sleigh)
        );
        assert_eq!(
            SeasonalProp::for_model_path("models/multiplayer/landmine/landmine_flag.md3"),
            None
        );
        assert_eq!(SeasonalProp::for_model_path(""), None);
    }
}

use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::camera::visibility::RenderLayers;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;

use super::fade::{FlareFade, FlareKind, FlareMaterials, FlareSource};
use super::sources::{corona_fixture_anchor, extract_fixture_bounds, extract_flare_sources};
use crate::render::bsp_loader::{LoadedMapAssets, PvsCluster};
use crate::render::coords::et_to_bevy_pos;
use crate::render::image_quality::{build_texture_image_from_raw, linear_to_srgb_u8_exact};
use crate::render::lighting::MapEntity;

/// Billboard of one [`FlareSource`].
#[derive(Component, Debug, Clone)]
pub struct FlareBillboard {
    /// Source.
    pub source: FlareSource,
    /// Fade state.
    pub fade: FlareFade,
    /// Own material (colour × intensity), drawn while the flare is partially faded.
    pub material: Handle<StandardMaterial>,
    /// Intensity last written into the material.
    pub applied: f32,
    /// Full-intensity material shared by every flare of the same colour: steady-state
    /// flares draw with it so they batch instead of each binding its own material. `None`
    /// keeps the flare on [`Self::material`].
    pub shared: Option<Handle<StandardMaterial>>,
    /// Last world occlusion trace: `(eye, visibility_fraction)`. The world clip is static, so a
    /// stationary eye reuses it instead of re-tracing every frame.
    pub last_trace: Option<(Vec3, f32)>,
}

/// Emitter position (ET Z-up) of the lamp fixture model a static corona belongs to
/// ([`corona_fixture_anchor`]). The glow is drawn centred here, depth-tested against the fixture
/// so it reads as a halo around the lamp instead of a ball floating in front of it; occlusion
/// traces keep using the mapper's [`FlareSource::origin`], which sits outside the fixture's clip.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct FlareFixtureAnchor(pub Vec3);

impl FlareFixtureAnchor {
    /// Position (ET Z-up) the glow of `flare` radiates from: its fixture anchor when it has one,
    /// the source origin otherwise.
    #[must_use]
    pub fn emitter(anchor: Option<&Self>, flare: &FlareBillboard) -> Vec3 {
        anchor.map_or(flare.source.origin, |a| a.0)
    }
}

/// Marks a root [`FlareBillboard`] tracking a networked `ET_CORONA` entity:
/// [`super::update_flares_system`] reads its origin (and `scale`) from the tracked entity's
/// propagated [`GlobalTransform`] each frame and despawns the billboard once the tracked entity is
/// gone, avoiding `TransformSystems::Propagate` double-transforming child coronas.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlareFollowsParent(pub Entity);

/// Components of a root dynamic corona billboard of `color` (`CG_Corona`, [`FlareFollowsParent`])
/// tracking `parent` without `ChildOf`. `quad` is a 2×2 rectangle mesh, `texture` the flare
/// image, and `cache` shares full-intensity materials by quantized colour.
pub fn corona_billboard_bundle(
    parent: Entity,
    color: Vec3,
    scale: f32,
    quad: Handle<Mesh>,
    texture: &Handle<Image>,
    cache: &mut FlareMaterials,
    materials: &mut Assets<StandardMaterial>,
) -> impl Bundle {
    let shared = cache.shared_full_intensity(color, texture, materials);
    (
        Name::new("Corona"),
        FlareBillboard {
            source: FlareSource {
                origin: Vec3::ZERO,
                color,
                scale,
                kind: FlareKind::Corona,
            },
            fade: FlareFade::default(),
            // Private fading material is allocated lazily while `0 < intensity < 1`.
            material: Handle::default(),
            applied: 0.0,
            shared: Some(shared.clone()),
            last_trace: None,
        },
        FlareFollowsParent(parent),
        Mesh3d(quad),
        MeshMaterial3d(shared),
        Transform::IDENTITY,
        Visibility::Hidden,
        // Billboards face and size for the main camera only; keep them off multiview PIPs.
        RenderLayers::layer(0),
        NotShadowCaster,
        NotShadowReceiver,
    )
}

/// Physically-inspired layered radial halo profile in linear radiance `[0, 1]` at normalized
/// quad coordinates `(dx, dy)` in `[-1, 1]`: crisp incandescent Gaussian core + tight inner
/// optical glow + steep exponential atmospheric falloff + subtle diffraction glint, windowed
/// smoothly to exact zero at `r = 1.0` so dark night walls never pick up a hazy outer disc.
#[must_use]
pub(super) fn corona_halo_radiance(dx: f32, dy: f32) -> f32 {
    let r = (dx * dx + dy * dy).sqrt();
    if r >= 1.0 {
        return 0.0;
    }
    let edge = ((1.0 - r) / 0.30).clamp(0.0, 1.0);
    let window = edge * edge * (3.0 - 2.0 * edge);
    let core = (-r * r * 200.0).exp();
    let inner = (-r * r * 52.0).exp();
    let halo = (-r * 10.5).exp();
    let glint = ((-dx.abs() * 34.0).exp() * (-dy * dy * 480.0).exp()
        + (-dy.abs() * 34.0).exp() * (-dx * dx * 480.0).exp())
        * 0.01;
    ((core * 0.852 + inner * 0.11 + halo * 0.018 + glint) * window).clamp(0.0, 1.0)
}

/// High-resolution sRGB-encoded simulated HDR radial halo texture (sRGB encoding allocates extra
/// precision to the dim exponential atmospheric tail to eliminate concentric 8-bit banding).
pub(super) fn simulated_corona_image() -> Image {
    const SIZE: u32 = 256;
    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        let dy = (y as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
        for x in 0..SIZE {
            let dx = (x as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let b = linear_to_srgb_u8_exact(corona_halo_radiance(dx, dy));
            data.extend_from_slice(&[b, b, b, 255]);
        }
    }
    let mut image =
        build_texture_image_from_raw(SIZE, SIZE, data, TextureFormat::Rgba8UnormSrgb, true);
    image.asset_usage = RenderAssetUsages::RENDER_WORLD;
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        ..default()
    });
    image
}

/// Spawns flare billboards when a new BSP is loaded.
pub fn spawn_map_flares_system(
    mut commands: Commands,
    loaded_map: Res<LoadedMapAssets>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut last_bsp: Local<Option<usize>>,
) {
    if !loaded_map.is_changed() {
        return;
    }
    let Some(bsp) = loaded_map.bsp.as_ref() else {
        return;
    };
    let ptr = Arc::as_ptr(bsp) as usize;
    if *last_bsp == Some(ptr) {
        return;
    }
    *last_bsp = Some(ptr);

    let sources = extract_flare_sources(bsp);
    if sources.is_empty() {
        return;
    }
    let texture = images.add(simulated_corona_image());
    let quad = meshes.add(Rectangle::new(2.0, 2.0));
    let fixtures = extract_fixture_bounds(bsp, &loaded_map.prefetched_gamemodels);

    let mut shared = FlareMaterials::default();
    let mut anchored = 0usize;
    for source in &sources {
        let cluster = bsp.point_cluster(source.origin);
        let shared_material = shared.shared_full_intensity(source.color, &texture, &mut materials);
        let anchor = match source.kind {
            FlareKind::Corona => corona_fixture_anchor(source.origin, &fixtures),
            FlareKind::Surface { .. } => None,
        };
        let mut entity = commands.spawn((
            Name::new("Flare"),
            MapEntity,
            PvsCluster::single(cluster),
            FlareBillboard {
                source: *source,
                fade: FlareFade::default(),
                // Private fading material is allocated lazily while `0 < intensity < 1`.
                material: Handle::default(),
                applied: 0.0,
                shared: Some(shared_material.clone()),
                last_trace: None,
            },
            Mesh3d(quad.clone()),
            MeshMaterial3d(shared_material),
            Transform::from_translation(et_to_bevy_pos(source.origin)),
            Visibility::Hidden,
            // Billboards face and size for the main camera only; keep them off PIPs.
            RenderLayers::layer(0),
            NotShadowCaster,
            NotShadowReceiver,
        ));
        if let Some(anchor) = anchor {
            entity.insert(FlareFixtureAnchor(anchor));
            anchored += 1;
        }
    }
    tracing::info!(flares = sources.len(), anchored, "spawned flares / coronas");
}

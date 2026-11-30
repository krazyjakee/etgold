//! Pre-built `bevy_hanabi` GPU effect asset builders and shared [`VfxEffectPresets`] resource.

use bevy::prelude::*;
use bevy_hanabi::{
    AccelModifier, AlphaMode as HanabiAlphaMode, Attribute, ColorBlendMask, ColorBlendMode,
    ColorOverLifetimeModifier, EffectAsset, ExprWriter, Gradient, LinearDragModifier, OrientMode,
    OrientModifier, RoundModifier, SetAttributeModifier, SetPositionSphereModifier,
    SetVelocitySphereModifier, ShapeDimension, SimulationSpace, SizeOverLifetimeModifier,
    SpawnerSettings,
};

use super::{TracerMaterialCache, VfxQuality};
use crate::vfx::effects::EffectLibrary;
use crate::vfx::particle_lighting::{add_particle_light_property, build_particle_light_color_expr};
use crate::vfx::smoke::{
    build_burning_tank_smoke_effect_with_depth, build_covert_smoke_effect_with_depth,
};
use crate::vfx::soft_particles::{AlphaDiscardModifier, SoftDepthParams, SoftPuffModifier};
use crate::vfx::sprites::{VfxSpriteKind, VfxSpriteTextures, attach_sprite_slot};

/// Pre-built `bevy_hanabi` [`EffectAsset`] handles and shared meshes/materials for combat VFX.
#[derive(Resource, Clone)]
pub struct VfxEffectPresets {
    pub explosion_fireball: Handle<EffectAsset>,
    pub explosion_fireball_classic: Handle<EffectAsset>,
    pub explosion_embers: Handle<EffectAsset>,
    pub muzzle_flash: Handle<EffectAsset>,
    pub muzzle_flash_classic: Handle<EffectAsset>,
    pub impact_sparks: Handle<EffectAsset>,
    pub tool_sparks: Handle<EffectAsset>,
    pub blood_puff: Handle<EffectAsset>,
    pub blood_puff_classic: Handle<EffectAsset>,
    pub blood_droplets: Handle<EffectAsset>,
    pub gib_burst: Handle<EffectAsset>,
    pub gib_burst_classic: Handle<EffectAsset>,
    pub flamethrower_jet: Handle<EffectAsset>,
    pub flamethrower_jet_classic: Handle<EffectAsset>,
    pub smoke_covert_enhanced: Handle<EffectAsset>,
    pub smoke_covert_classic: Handle<EffectAsset>,
    pub smoke_burning_tank: Handle<EffectAsset>,
    /// Depth-soft variants (scene-depth fade, used on every quality with
    /// `r_expSoftParticles 1`).
    pub explosion_fireball_soft_depth: Handle<EffectAsset>,
    pub flamethrower_jet_soft_depth: Handle<EffectAsset>,
    pub smoke_covert_enhanced_soft_depth: Handle<EffectAsset>,
    pub smoke_covert_classic_soft_depth: Handle<EffectAsset>,
    pub smoke_burning_tank_soft_depth: Handle<EffectAsset>,
    pub shell_casing_mesh: Handle<Mesh>,
    pub shell_casing_cylinder_mesh: Handle<Mesh>,
    pub shell_casing_material: Handle<StandardMaterial>,
    pub debris_wood_mesh: Handle<Mesh>,
    pub debris_wood_material: Handle<StandardMaterial>,
    pub debris_stone_mesh: Handle<Mesh>,
    pub debris_stone_material: Handle<StandardMaterial>,
    pub debris_snow_material: Handle<StandardMaterial>,
    pub bubble_mesh: Handle<Mesh>,
    pub bubble_material: Handle<StandardMaterial>,
    pub gib_chunk_mesh: Handle<Mesh>,
    pub gib_chunk_material: Handle<StandardMaterial>,
    pub tracer_mesh: Handle<Mesh>,
    pub tracer_materials: TracerMaterialCache,
    /// Surface impacts, explosion stages, puffs, trails, fire and bubbles.
    pub fx: EffectLibrary,
    /// Persistent stock W:ET sprite texture handles updated in-place on VFS mount.
    pub sprites: VfxSpriteTextures,
}

impl VfxEffectPresets {
    /// Test helper: the depth-soft handles `(fireball, flamethrower, covert enhanced,
    /// covert classic, burning tank)`.
    #[cfg(test)]
    pub(super) fn clone_handles(
        &self,
    ) -> (
        Handle<EffectAsset>,
        Handle<EffectAsset>,
        Handle<EffectAsset>,
        Handle<EffectAsset>,
        Handle<EffectAsset>,
    ) {
        (
            self.explosion_fireball_soft_depth.clone(),
            self.flamethrower_jet_soft_depth.clone(),
            self.smoke_covert_enhanced_soft_depth.clone(),
            self.smoke_covert_classic_soft_depth.clone(),
            self.smoke_burning_tank_soft_depth.clone(),
        )
    }

    /// Selects the soft or classic hard-edge fireball preset according to `quality`.
    #[must_use]
    pub fn fireball_for(&self, quality: VfxQuality) -> Handle<EffectAsset> {
        if quality.soft_particles_enabled() {
            self.explosion_fireball.clone()
        } else {
            self.explosion_fireball_classic.clone()
        }
    }

    /// Selects the soft or classic hard-edge muzzle flash preset according to `quality`.
    #[must_use]
    pub fn muzzle_flash_for(&self, quality: VfxQuality) -> Handle<EffectAsset> {
        if quality.soft_particles_enabled() {
            self.muzzle_flash.clone()
        } else {
            self.muzzle_flash_classic.clone()
        }
    }

    /// Selects the soft or classic hard-edge flamethrower preset according to `quality`.
    #[must_use]
    pub fn flamethrower_for(&self, quality: VfxQuality) -> Handle<EffectAsset> {
        if quality.soft_particles_enabled() {
            self.flamethrower_jet.clone()
        } else {
            self.flamethrower_jet_classic.clone()
        }
    }

    /// Selects the soft or classic hard-edge crimson blood puff preset according to `quality`.
    #[must_use]
    pub fn blood_puff_for(&self, quality: VfxQuality) -> Handle<EffectAsset> {
        if quality.soft_particles_enabled() {
            self.blood_puff.clone()
        } else {
            self.blood_puff_classic.clone()
        }
    }

    /// Selects the soft or classic hard-edge crimson gib burst preset according to `quality`.
    #[must_use]
    pub fn gib_burst_for(&self, quality: VfxQuality) -> Handle<EffectAsset> {
        if quality.soft_particles_enabled() {
            self.gib_burst.clone()
        } else {
            self.gib_burst_classic.clone()
        }
    }

    /// Maps a hard smoke/fire/explosion effect handle to its scene-depth soft variant.
    #[must_use]
    pub fn soft_depth_variant_for(
        &self,
        handle: &Handle<EffectAsset>,
    ) -> Option<Handle<EffectAsset>> {
        if *handle == self.smoke_covert_enhanced {
            Some(self.smoke_covert_enhanced_soft_depth.clone())
        } else if *handle == self.smoke_covert_classic {
            Some(self.smoke_covert_classic_soft_depth.clone())
        } else if *handle == self.smoke_burning_tank {
            Some(self.smoke_burning_tank_soft_depth.clone())
        } else if *handle == self.explosion_fireball || *handle == self.explosion_fireball_classic {
            Some(self.explosion_fireball_soft_depth.clone())
        } else if *handle == self.flamethrower_jet || *handle == self.flamethrower_jet_classic {
            Some(self.flamethrower_jet_soft_depth.clone())
        } else if *handle == self.fx.blast_smoke {
            Some(self.fx.blast_smoke_soft_depth.clone())
        } else if *handle == self.fx.smoke_puff {
            Some(self.fx.smoke_puff_soft_depth.clone())
        } else if *handle == self.fx.smoke_column {
            Some(self.fx.smoke_column_soft_depth.clone())
        } else if *handle == self.fx.fire {
            Some(self.fx.fire_soft_depth.clone())
        } else if *handle == self.fx.flame_stream {
            Some(self.fx.flame_stream_soft_depth.clone())
        } else {
            None
        }
    }
}

/// Startup system registering all `bevy_hanabi` [`EffectAsset`] presets and helper meshes.
pub fn init_vfx_presets(
    mut commands: Commands,
    mut effects: ResMut<Assets<EffectAsset>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: Option<ResMut<Assets<Image>>>,
) {
    let explosion_fireball = effects.add(build_explosion_fireball_effect_with_soft(true));
    let explosion_fireball_classic = effects.add(build_explosion_fireball_effect_with_soft(false));
    let explosion_fireball_soft_depth = effects.add(build_explosion_fireball_effect_variant(
        true,
        Some(SoftDepthParams::FIRE),
    ));
    let flamethrower_jet_soft_depth = effects.add(build_flamethrower_jet_effect_variant(
        true,
        Some(SoftDepthParams::FIRE),
    ));
    let smoke_covert_enhanced_soft_depth = effects.add(build_covert_smoke_effect_with_depth(
        VfxQuality::Enhanced,
        Some(SoftDepthParams::COVERT_SMOKE),
    ));
    let smoke_covert_classic_soft_depth = effects.add(build_covert_smoke_effect_with_depth(
        VfxQuality::Classic,
        Some(SoftDepthParams::COVERT_SMOKE),
    ));
    let smoke_burning_tank_soft_depth = effects.add(build_burning_tank_smoke_effect_with_depth(
        Some(SoftDepthParams::FIRE),
    ));
    let explosion_embers = effects.add(build_explosion_embers_effect());
    let muzzle_flash = effects.add(build_muzzle_flash_effect_with_soft(true));
    let muzzle_flash_classic = effects.add(build_muzzle_flash_effect_with_soft(false));
    let impact_sparks = effects.add(build_impact_sparks_effect());
    let tool_sparks = effects.add(build_tool_sparks_effect());
    let blood_puff = effects.add(build_blood_puff_effect(true));
    let blood_puff_classic = effects.add(build_blood_puff_effect(false));
    let blood_droplets = effects.add(build_blood_droplets_effect());
    let gib_burst = effects.add(build_gib_burst_effect(true));
    let gib_burst_classic = effects.add(build_gib_burst_effect(false));
    let flamethrower_jet = effects.add(build_flamethrower_jet_effect_with_soft(true));
    let flamethrower_jet_classic = effects.add(build_flamethrower_jet_effect_with_soft(false));
    let smoke_covert_enhanced = effects.add(build_covert_smoke_effect_with_depth(
        VfxQuality::Enhanced,
        None,
    ));
    let smoke_covert_classic = effects.add(build_covert_smoke_effect_with_depth(
        VfxQuality::Classic,
        None,
    ));
    let smoke_burning_tank = effects.add(build_burning_tank_smoke_effect_with_depth(None));

    let shell_casing_mesh = meshes.add(Cuboid::new(0.8, 0.8, 2.2));
    let shell_casing_cylinder_mesh =
        meshes.add(Cylinder::new(0.36, 2.2).mesh().resolution(8).build());
    let shell_casing_material = materials.add(StandardMaterial {
        base_color: Color::srgb(0.88, 0.71, 0.28),
        metallic: 0.92,
        perceptual_roughness: 0.24,
        ..default()
    });
    let debris_wood_mesh = meshes.add(Cuboid::new(0.55, 0.35, 3.2));
    let debris_wood_material = materials.add(StandardMaterial {
        base_color: Color::srgb(0.48, 0.32, 0.18),
        perceptual_roughness: 0.85,
        ..default()
    });
    let debris_stone_mesh = meshes.add(Cuboid::new(1.1, 0.9, 1.0));
    let debris_stone_material = materials.add(StandardMaterial {
        base_color: Color::srgb(0.54, 0.52, 0.49),
        perceptual_roughness: 0.90,
        ..default()
    });
    let debris_snow_material = materials.add(StandardMaterial {
        base_color: Color::srgb(0.88, 0.92, 0.96),
        perceptual_roughness: 0.72,
        ..default()
    });
    let bubble_mesh = meshes.add(Sphere::new(0.85).mesh().ico(2).expect("ico(2) sphere mesh"));
    let bubble_material = materials.add(StandardMaterial {
        base_color: Color::srgba(0.80, 0.95, 1.0, 0.38),
        emissive: LinearRgba::rgb(0.24, 0.44, 0.54),
        alpha_mode: AlphaMode::Blend,
        unlit: true,
        ..default()
    });
    let gib_chunk_mesh = meshes.add(Cuboid::new(3.2, 2.4, 3.8));
    let gib_chunk_material = materials.add(StandardMaterial {
        base_color: Color::srgb(0.24, 0.02, 0.02),
        perceptual_roughness: 0.88,
        reflectance: 0.08,
        ..default()
    });
    let tracer_mesh = meshes.add(Cuboid::new(0.45, 0.45, 1.0));

    commands.insert_resource(VfxEffectPresets {
        explosion_fireball,
        explosion_fireball_classic,
        explosion_embers,
        muzzle_flash,
        muzzle_flash_classic,
        impact_sparks,
        tool_sparks,
        blood_puff,
        blood_puff_classic,
        blood_droplets,
        gib_burst,
        gib_burst_classic,
        flamethrower_jet,
        flamethrower_jet_classic,
        smoke_covert_enhanced,
        smoke_covert_classic,
        smoke_burning_tank,
        explosion_fireball_soft_depth,
        flamethrower_jet_soft_depth,
        smoke_covert_enhanced_soft_depth,
        smoke_covert_classic_soft_depth,
        smoke_burning_tank_soft_depth,
        shell_casing_mesh,
        shell_casing_cylinder_mesh,
        shell_casing_material,
        debris_wood_mesh,
        debris_wood_material,
        debris_stone_mesh,
        debris_stone_material,
        debris_snow_material,
        bubble_mesh,
        bubble_material,
        gib_chunk_mesh,
        gib_chunk_material,
        tracer_mesh,
        tracer_materials: TracerMaterialCache::default(),
        fx: EffectLibrary::new(&mut effects),
        sprites: images
            .as_deref_mut()
            .map_or_else(VfxSpriteTextures::default, VfxSpriteTextures::new),
    });
}

fn build_explosion_fireball_effect_with_soft(soft: bool) -> EffectAsset {
    build_explosion_fireball_effect_variant(soft, None)
}

/// Fireball burst; `depth` adds the scene-depth soft fade.
#[must_use]
pub fn build_explosion_fireball_effect_variant(
    soft: bool,
    depth: Option<SoftDepthParams>,
) -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(4.0, 3.2, 1.6, 1.0));
    color_gradient.add_key(0.22, Vec4::new(2.8, 1.1, 0.2, 0.95));
    color_gradient.add_key(
        0.55,
        Vec4::new(0.55, 0.22, 0.08, if soft { 0.65 } else { 0.8 }),
    );
    color_gradient.add_key(1.0, Vec4::new(0.12, 0.12, 0.12, 0.0));

    let mut size_gradient = Gradient::new();
    size_gradient.add_key(0.0, Vec3::splat(6.0));
    size_gradient.add_key(0.35, Vec3::splat(22.0));
    size_gradient.add_key(1.0, Vec3::splat(34.0));

    let writer = ExprWriter::new();
    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: writer.lit(12.0).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetVelocitySphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        speed: writer.lit(45.0).uniform(writer.lit(150.0)).expr(),
    };
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.45).uniform(writer.lit(0.95)).expr(),
    );
    let update_drag = LinearDragModifier::new(writer.lit(3.2).expr());
    let update_buoyancy = AccelModifier::new(writer.lit(Vec3::new(0.0, 65.0, 0.0)).expr());
    let mut module = writer.finish();
    let depth_fade = depth.map(|d| d.attach(&mut module, false));
    let sprite_tex = attach_sprite_slot(&mut module, VfxSpriteKind::ExplosionFire);

    let asset = EffectAsset::new(256, SpawnerSettings::once(72.0.into()), module)
        .with_name(match (soft, depth.is_some()) {
            (_, true) => "et_explosion_fireball_soft_depth",
            (true, false) => "et_explosion_fireball",
            (false, false) => "et_explosion_fireball_classic",
        })
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(HanabiAlphaMode::Blend)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .update(update_drag)
        .update(update_buoyancy)
        .render(ColorOverLifetimeModifier {
            gradient: color_gradient,
            blend: ColorBlendMode::Overwrite,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size_gradient,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::FaceCameraPosition))
        .render(sprite_tex)
        .render(AlphaDiscardModifier);

    if let Some(fade) = depth_fade {
        asset.render(fade)
    } else {
        asset
    }
}

/// Builds the glowing ballistic embers burst accompanying explosions.
#[must_use]
pub fn build_explosion_embers_effect() -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(4.0, 2.4, 0.7, 1.0));
    color_gradient.add_key(0.6, Vec4::new(2.0, 0.65, 0.1, 0.9));
    color_gradient.add_key(1.0, Vec4::new(0.4, 0.08, 0.02, 0.0));

    let mut size_gradient = Gradient::new();
    size_gradient.add_key(0.0, Vec3::new(3.5, 1.1, 1.0));
    size_gradient.add_key(1.0, Vec3::new(0.8, 0.4, 1.0));

    let writer = ExprWriter::new();
    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: writer.lit(8.0).expr(),
        dimension: ShapeDimension::Surface,
    };
    let init_vel = SetVelocitySphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        speed: writer.lit(120.0).uniform(writer.lit(340.0)).expr(),
    };
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.6).uniform(writer.lit(1.35)).expr(),
    );
    let update_gravity = AccelModifier::new(writer.lit(Vec3::new(0.0, -320.0, 0.0)).expr());
    let update_drag = LinearDragModifier::new(writer.lit(1.2).expr());
    let mut module = writer.finish();
    let sprite_tex = attach_sprite_slot(&mut module, VfxSpriteKind::Spark);

    EffectAsset::new(256, SpawnerSettings::once(96.0.into()), module)
        .with_name("et_explosion_embers")
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(HanabiAlphaMode::Add)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .update(update_gravity)
        .update(update_drag)
        .render(ColorOverLifetimeModifier {
            gradient: color_gradient,
            blend: ColorBlendMode::Overwrite,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size_gradient,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::AlongVelocity))
        .render(sprite_tex)
}

fn build_muzzle_flash_effect_with_soft(soft: bool) -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(3.8, 2.9, 1.2, 1.0));
    color_gradient.add_key(
        0.5,
        Vec4::new(2.2, 1.0, 0.25, if soft { 0.7 } else { 0.85 }),
    );
    color_gradient.add_key(1.0, Vec4::new(0.5, 0.18, 0.05, 0.0));

    let mut size_gradient = Gradient::new();
    size_gradient.add_key(0.0, Vec3::splat(5.5));
    size_gradient.add_key(1.0, Vec3::splat(1.2));

    let writer = ExprWriter::new();
    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: writer.lit(1.5).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        writer
            .lit(Vec3::new(-18.0, -18.0, 65.0))
            .uniform(writer.lit(Vec3::new(18.0, 18.0, 140.0)))
            .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.04).uniform(writer.lit(0.075)).expr(),
    );
    let roundness = soft.then(|| writer.lit(1.0).expr());

    let asset = EffectAsset::new(64, SpawnerSettings::once(18.0.into()), writer.finish())
        .with_name(if soft {
            "et_muzzle_flash"
        } else {
            "et_muzzle_flash_classic"
        })
        .with_simulation_space(SimulationSpace::Local)
        .with_alpha_mode(HanabiAlphaMode::Add)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .render(ColorOverLifetimeModifier {
            gradient: color_gradient,
            blend: ColorBlendMode::Overwrite,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size_gradient,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::FaceCameraPosition));

    if let Some(roundness) = roundness {
        asset.render(RoundModifier { roundness })
    } else {
        asset
    }
}

/// Builds a directional impact spark spray oriented along the emitter's local `+Y` axis.
#[must_use]
pub fn build_impact_sparks_effect() -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(3.5, 2.7, 1.3, 1.0));
    color_gradient.add_key(0.55, Vec4::new(2.2, 1.1, 0.25, 0.85));
    color_gradient.add_key(1.0, Vec4::new(0.8, 0.25, 0.05, 0.0));

    let mut size_gradient = Gradient::new();
    size_gradient.add_key(0.0, Vec3::new(3.0, 0.7, 1.0));
    size_gradient.add_key(1.0, Vec3::new(0.6, 0.3, 1.0));

    let writer = ExprWriter::new();
    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: writer.lit(1.0).expr(),
        dimension: ShapeDimension::Surface,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        writer
            .lit(Vec3::new(-70.0, 40.0, -70.0))
            .uniform(writer.lit(Vec3::new(70.0, 165.0, 70.0)))
            .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.18).uniform(writer.lit(0.42)).expr(),
    );
    let update_gravity = AccelModifier::new(writer.lit(Vec3::new(0.0, -340.0, 0.0)).expr());
    let mut module = writer.finish();
    let sprite_tex = attach_sprite_slot(&mut module, VfxSpriteKind::Spark);

    EffectAsset::new(96, SpawnerSettings::once(24.0.into()), module)
        .with_name("et_impact_sparks")
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(HanabiAlphaMode::Add)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .update(update_gravity)
        .render(ColorOverLifetimeModifier {
            gradient: color_gradient,
            blend: ColorBlendMode::Overwrite,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size_gradient,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::AlongVelocity))
        .render(sprite_tex)
}

/// Builds subtle, fine metallic repair/construction sparks for `WP_PLIERS` oriented along `+Y`
/// (delicate warm streaks without blinding flashes or dynamic lights).
#[must_use]
pub fn build_tool_sparks_effect() -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(2.4, 1.9, 1.0, 0.95));
    color_gradient.add_key(0.5, Vec4::new(1.6, 0.85, 0.25, 0.75));
    color_gradient.add_key(1.0, Vec4::new(0.5, 0.15, 0.03, 0.0));

    let mut size_gradient = Gradient::new();
    size_gradient.add_key(0.0, Vec3::new(1.4, 0.35, 1.0));
    size_gradient.add_key(1.0, Vec3::new(0.35, 0.15, 1.0));

    let writer = ExprWriter::new();
    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: writer.lit(1.5).expr(),
        dimension: ShapeDimension::Surface,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        writer
            .lit(Vec3::new(-35.0, 15.0, -35.0))
            .uniform(writer.lit(Vec3::new(35.0, 75.0, 35.0)))
            .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.12).uniform(writer.lit(0.28)).expr(),
    );
    let update_gravity = AccelModifier::new(writer.lit(Vec3::new(0.0, -280.0, 0.0)).expr());
    let mut module = writer.finish();
    let sprite_tex = attach_sprite_slot(&mut module, VfxSpriteKind::Spark);

    EffectAsset::new(32, SpawnerSettings::once(7.0.into()), module)
        .with_name("et_tool_sparks")
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(HanabiAlphaMode::Add)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .update(update_gravity)
        .render(ColorOverLifetimeModifier {
            gradient: color_gradient,
            blend: ColorBlendMode::Overwrite,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size_gradient,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::AlongVelocity))
        .render(sprite_tex)
}

/// Builds a deep arterial-crimson blood mist burst for flesh impacts (feathered alpha-blended
/// mist with scene lighting, never flat cutout discs or additive metallic sparks).
#[must_use]
pub fn build_blood_puff_effect(soft: bool) -> EffectAsset {
    // Linear RGB: deep arterial crimson darkening as the mist disperses (avoids neon-pink sRGB
    // blow-out when rendered in Bevy's linear pipeline).
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(0.32, 0.009, 0.009, 0.0));
    color_gradient.add_key(
        0.10,
        Vec4::new(0.28, 0.008, 0.008, if soft { 0.78 } else { 0.86 }),
    );
    color_gradient.add_key(
        0.52,
        Vec4::new(0.15, 0.004, 0.005, if soft { 0.46 } else { 0.60 }),
    );
    color_gradient.add_key(1.0, Vec4::new(0.06, 0.002, 0.002, 0.0));

    let mut size_gradient = Gradient::new();
    size_gradient.add_key(0.0, Vec3::splat(3.4));
    size_gradient.add_key(0.35, Vec3::splat(9.5));
    size_gradient.add_key(1.0, Vec3::splat(14.0));

    let writer = ExprWriter::new();
    let light_prop = add_particle_light_property(&writer);
    let light_expr = build_particle_light_color_expr(&writer, light_prop, None);
    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: writer.lit(2.4).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        writer
            .lit(Vec3::new(-32.0, 14.0, -32.0))
            .uniform(writer.lit(Vec3::new(32.0, 72.0, 32.0)))
            .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.24).uniform(writer.lit(0.52)).expr(),
    );
    let init_light = SetAttributeModifier::new(Attribute::HDR_COLOR, light_expr);
    let update_light = SetAttributeModifier::new(Attribute::HDR_COLOR, light_expr);
    let update_gravity = AccelModifier::new(writer.lit(Vec3::new(0.0, -140.0, 0.0)).expr());
    let update_drag = LinearDragModifier::new(writer.lit(3.2).expr());
    let mut module = writer.finish();
    let sprite_tex = attach_sprite_slot(&mut module, VfxSpriteKind::BloodCloud);

    EffectAsset::new(96, SpawnerSettings::once(18.0.into()), module)
        .with_name(if soft {
            "et_blood_puff"
        } else {
            "et_blood_puff_classic"
        })
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(HanabiAlphaMode::Blend)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .init(init_light)
        .update(update_gravity)
        .update(update_drag)
        .update(update_light)
        .render(ColorOverLifetimeModifier {
            gradient: color_gradient,
            blend: ColorBlendMode::Modulate,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size_gradient,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::FaceCameraPosition))
        .render(sprite_tex)
}

/// Builds fast, velocity-aligned arterial blood droplets spraying out of flesh impacts and gibs.
#[must_use]
pub fn build_blood_droplets_effect() -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(0.36, 0.010, 0.010, 0.96));
    color_gradient.add_key(0.55, Vec4::new(0.18, 0.004, 0.004, 0.84));
    color_gradient.add_key(1.0, Vec4::new(0.08, 0.002, 0.002, 0.0));

    let mut size_gradient = Gradient::new();
    size_gradient.add_key(0.0, Vec3::new(3.2, 1.8, 1.0));
    size_gradient.add_key(0.5, Vec3::new(2.2, 1.3, 1.0));
    size_gradient.add_key(1.0, Vec3::new(1.3, 0.8, 1.0));

    let writer = ExprWriter::new();
    let light_prop = add_particle_light_property(&writer);
    let light_expr = build_particle_light_color_expr(&writer, light_prop, None);
    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: writer.lit(1.6).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        writer
            .lit(Vec3::new(-78.0, 35.0, -78.0))
            .uniform(writer.lit(Vec3::new(78.0, 175.0, 78.0)))
            .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.22).uniform(writer.lit(0.50)).expr(),
    );
    let init_light = SetAttributeModifier::new(Attribute::HDR_COLOR, light_expr);
    let update_light = SetAttributeModifier::new(Attribute::HDR_COLOR, light_expr);
    let update_gravity = AccelModifier::new(writer.lit(Vec3::new(0.0, -560.0, 0.0)).expr());
    let update_drag = LinearDragModifier::new(writer.lit(0.6).expr());
    let mut module = writer.finish();
    let sprite_tex = attach_sprite_slot(&mut module, VfxSpriteKind::BloodSplat);

    EffectAsset::new(128, SpawnerSettings::once(22.0.into()), module)
        .with_name("et_blood_droplets")
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(HanabiAlphaMode::Blend)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .init(init_light)
        .update(update_gravity)
        .update(update_drag)
        .update(update_light)
        .render(ColorOverLifetimeModifier {
            gradient: color_gradient,
            blend: ColorBlendMode::Modulate,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size_gradient,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::AlongVelocity))
        .render(sprite_tex)
}

/// Builds a heavier crimson gore spray burst for player gibbing (`EV_GIB_PLAYER`).
#[must_use]
pub fn build_gib_burst_effect(soft: bool) -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(0.30, 0.008, 0.008, 0.0));
    color_gradient.add_key(
        0.08,
        Vec4::new(0.26, 0.007, 0.007, if soft { 0.88 } else { 0.94 }),
    );
    color_gradient.add_key(
        0.52,
        Vec4::new(0.14, 0.004, 0.004, if soft { 0.56 } else { 0.72 }),
    );
    color_gradient.add_key(1.0, Vec4::new(0.05, 0.001, 0.002, 0.0));

    let mut size_gradient = Gradient::new();
    size_gradient.add_key(0.0, Vec3::splat(6.0));
    size_gradient.add_key(0.45, Vec3::splat(16.0));
    size_gradient.add_key(1.0, Vec3::splat(22.0));

    let writer = ExprWriter::new();
    let light_prop = add_particle_light_property(&writer);
    let light_expr = build_particle_light_color_expr(&writer, light_prop, None);
    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: writer.lit(8.0).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetVelocitySphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        speed: writer.lit(48.0).uniform(writer.lit(155.0)).expr(),
    };
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.38).uniform(writer.lit(0.82)).expr(),
    );
    let init_light = SetAttributeModifier::new(Attribute::HDR_COLOR, light_expr);
    let update_light = SetAttributeModifier::new(Attribute::HDR_COLOR, light_expr);
    let update_gravity = AccelModifier::new(writer.lit(Vec3::new(0.0, -340.0, 0.0)).expr());
    let update_drag = LinearDragModifier::new(writer.lit(1.9).expr());
    let mut module = writer.finish();
    let sprite_tex = attach_sprite_slot(&mut module, VfxSpriteKind::BloodCloud);

    EffectAsset::new(192, SpawnerSettings::once(42.0.into()), module)
        .with_name(if soft {
            "et_gib_burst"
        } else {
            "et_gib_burst_classic"
        })
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(HanabiAlphaMode::Blend)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .init(init_light)
        .update(update_gravity)
        .update(update_drag)
        .update(update_light)
        .render(ColorOverLifetimeModifier {
            gradient: color_gradient,
            blend: ColorBlendMode::Modulate,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size_gradient,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::FaceCameraPosition))
        .render(sprite_tex)
}

fn build_flamethrower_jet_effect_with_soft(soft: bool) -> EffectAsset {
    build_flamethrower_jet_effect_variant(soft, None)
}

/// Flamethrower jet; `depth` adds the scene-depth soft fade (additive: colour fades).
#[must_use]
pub fn build_flamethrower_jet_effect_variant(
    soft: bool,
    depth: Option<SoftDepthParams>,
) -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(3.2, 2.4, 1.1, 0.95));
    color_gradient.add_key(0.3, Vec4::new(2.5, 0.95, 0.15, 0.85));
    color_gradient.add_key(
        0.75,
        Vec4::new(0.9, 0.22, 0.04, if soft { 0.45 } else { 0.65 }),
    );
    color_gradient.add_key(1.0, Vec4::new(0.18, 0.14, 0.12, 0.0));

    let mut size_gradient = Gradient::new();
    size_gradient.add_key(0.0, Vec3::splat(4.5));
    size_gradient.add_key(0.5, Vec3::splat(14.0));
    size_gradient.add_key(1.0, Vec3::splat(22.0));

    let writer = ExprWriter::new();
    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: writer.lit(2.0).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        writer
            .lit(Vec3::new(-24.0, -14.0, 260.0))
            .uniform(writer.lit(Vec3::new(24.0, 28.0, 380.0)))
            .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.35).uniform(writer.lit(0.65)).expr(),
    );
    let update_drag = LinearDragModifier::new(writer.lit(1.6).expr());
    let update_lift = AccelModifier::new(writer.lit(Vec3::new(0.0, 85.0, 0.0)).expr());
    let mut module = writer.finish();
    let depth_fade = depth.map(|d| d.attach(&mut module, true));

    let asset = EffectAsset::new(128, SpawnerSettings::once(22.0.into()), module)
        .with_name(match (soft, depth.is_some()) {
            (_, true) => "et_flamethrower_jet_soft_depth",
            (true, false) => "et_flamethrower_jet",
            (false, false) => "et_flamethrower_jet_classic",
        })
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(HanabiAlphaMode::Add)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .update(update_drag)
        .update(update_lift)
        .render(ColorOverLifetimeModifier {
            gradient: color_gradient,
            blend: ColorBlendMode::Overwrite,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size_gradient,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::FaceCameraPosition));

    let asset = if soft || depth_fade.is_some() {
        asset.render(SoftPuffModifier {
            inner: 0.25,
            additive: true,
        })
    } else {
        asset
    };
    if let Some(fade) = depth_fade {
        asset.render(fade)
    } else {
        asset
    }
}

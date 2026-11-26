//! Runtime shader remapping (#63): `remapShader` server commands and `CS_SHADERSTATE`
//! (`trap_R_RemapShader`) swap the material of every world / brush-model and `.md3` / `.mdc`
//! model surface drawn with the old shader to the new one; remapping a shader to itself (or to
//! an empty name) reverts it (ET `R_RemapShader`, #286).
//!
//! - `timeOffset`: the replacement's stage clock restarts when the remap is applied
//!   (`tess.shaderTime = floatTime - timeOffset`, where the server passes its time at the
//!   remap); remaps without an offset keep the global clock.
//! - Targets with `surfaceparm nodraw` hide the surfaces instead of drawing a missing texture.
//! - Sky surfaces are drawn by `render/sky.rs` (`SkyMaterial`) and are not remapped here.
//!
//! Bridge API: write [`ShaderRemapEvent`] messages (e.g. `ShaderRemapEvent::from(&remap)` for
//! each `etgold_cgame::CGameShaderRemap`). The table persists across map loads (configstrings
//! usually arrive before the BSP finishes loading); call [`ShaderRemapState::clear`] on
//! disconnect.

use std::collections::HashMap;
use std::sync::Arc;

use bevy::asset::AssetId;
use bevy::prelude::*;
use etgold_cgame::CGameShaderRemap;
use etgold_shader::{ShaderLibrary, normalize_shader_name};

use super::bsp_loader::{
    MapVfsResource, TextureCache, build_model_shader_material, build_shader_material,
};
use super::material::{
    LightgridVariantKey, ModelMaterialCache, Q3_FLAG_NODRAW, Q3EnhancedMaterial,
    Q3MaterialAnimations, plain_q3_material,
};
use super::presets::RenderSettings;

/// Message requesting a renderer shader remap (`trap_R_RemapShader(old, new, timeOffset)`).
#[derive(Message, Debug, Clone, PartialEq)]
pub struct ShaderRemapEvent {
    /// Shader to replace on every surface that uses it.
    pub old_shader: String,
    /// Replacement shader (empty or equal to `old_shader` reverts the remap).
    pub new_shader: String,
    /// Shader time offset in seconds (server time of the remap; `0` keeps the global clock).
    pub time_offset: f32,
}

impl ShaderRemapEvent {
    /// Creates a remap of `old_shader` to `new_shader`.
    #[must_use]
    pub fn new(old_shader: impl Into<String>, new_shader: impl Into<String>) -> Self {
        Self {
            old_shader: old_shader.into(),
            new_shader: new_shader.into(),
            time_offset: 0.0,
        }
    }
}

impl From<&CGameShaderRemap> for ShaderRemapEvent {
    fn from(remap: &CGameShaderRemap) -> Self {
        Self {
            old_shader: remap.old_shader.clone(),
            new_shader: remap.new_shader.clone(),
            time_offset: remap.time_offset,
        }
    }
}

/// One active remap entry.
#[derive(Debug, Clone, PartialEq)]
pub struct ShaderRemapEntry {
    /// Normalized replacement shader name.
    pub new_shader: String,
    /// Time offset in seconds.
    pub time_offset: f32,
}

/// Pure remap table keyed by normalized shader name (ET `shader_t::remappedShader`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ShaderRemapTable {
    entries: HashMap<String, ShaderRemapEntry>,
}

impl ShaderRemapTable {
    /// Applies a remap; returns `true` if the table changed. Remapping to itself or to an
    /// empty name removes the entry (revert).
    pub fn apply(&mut self, old_shader: &str, new_shader: &str, time_offset: f32) -> bool {
        let old = normalize_shader_name(old_shader);
        if old.is_empty() {
            return false;
        }
        let new = normalize_shader_name(new_shader);
        if new.is_empty() || new == old {
            return self.entries.remove(&old).is_some();
        }
        let entry = ShaderRemapEntry {
            new_shader: new,
            time_offset,
        };
        if self.entries.get(&old) == Some(&entry) {
            return false;
        }
        self.entries.insert(old, entry);
        true
    }

    /// Shader actually drawn for `shader` (single hop, like ET which follows one
    /// `remappedShader` pointer).
    #[must_use]
    pub fn resolve<'a>(&'a self, shader: &'a str) -> &'a str {
        let key = normalize_shader_name(shader);
        self.entries
            .get(&key)
            .map_or(shader, |e| e.new_shader.as_str())
    }

    /// Active entry for `shader`, if remapped.
    #[must_use]
    pub fn get(&self, shader: &str) -> Option<&ShaderRemapEntry> {
        self.entries.get(&normalize_shader_name(shader))
    }

    /// Number of active remaps.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no remap is active.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Removes every remap; returns `true` if anything was removed.
    pub fn clear(&mut self) -> bool {
        let had = !self.entries.is_empty();
        self.entries.clear();
        had
    }
}

/// Renderer-side remap state: the [`ShaderRemapTable`] plus the shader identity of every map
/// material so surfaces can be swapped and reverted.
#[derive(Resource, Debug, Default)]
pub struct ShaderRemapState {
    /// Active remaps.
    pub table: ShaderRemapTable,
    /// `(normalized shader, has_lightmap)` of every map material built by the BSP loader.
    material_shaders: HashMap<AssetId<Q3EnhancedMaterial>, (String, bool)>,
    /// Materials built for remap targets.
    remap_materials: HashMap<RemapTargetKey, Handle<Q3EnhancedMaterial>>,
    /// Set when the table changed and surfaces must be re-evaluated.
    dirty: bool,
}

impl ShaderRemapState {
    /// Records the shader a map material was built from (called by the BSP loader).
    pub fn register_material(
        &mut self,
        material: &Handle<Q3EnhancedMaterial>,
        shader: &str,
        has_lightmap: bool,
    ) {
        self.material_shaders
            .insert(material.id(), (normalize_shader_name(shader), has_lightmap));
    }

    /// Forgets per-map materials (map change); the remap table itself is kept.
    pub fn reset_map_materials(&mut self) {
        self.material_shaders.clear();
        self.remap_materials.clear();
        self.dirty = true;
    }

    /// Clears all remaps (disconnect), reverting surfaces on the next update.
    pub fn clear(&mut self) {
        if self.table.clear() {
            self.dirty = true;
        }
    }

    /// Applies a [`ShaderRemapEvent`].
    pub fn apply_event(&mut self, event: &ShaderRemapEvent) {
        if self
            .table
            .apply(&event.old_shader, &event.new_shader, event.time_offset)
        {
            self.dirty = true;
        }
    }
}

/// Identity of a built remap target material.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RemapTargetKey {
    /// Normalized target shader.
    shader: String,
    /// Built with a BSP lightmap.
    has_lightmap: bool,
    /// Model surface: lightgrid variant of a model template (`None` = map surface).
    model: Option<Option<LightgridVariantKey>>,
    /// `timeOffset` bits (`0.0` keeps the global clock).
    time_offset: u32,
}

/// Where a surface's original material came from.
struct SurfaceSource {
    /// Normalized shader name.
    shader: String,
    /// BSP lightmap (map surfaces).
    has_lightmap: bool,
    /// Model template lightgrid key (`Some(None)` = template itself), `None` for map surfaces.
    model: Option<Option<LightgridVariantKey>>,
}

/// Original (unremapped) material of a surface whose material is currently remapped.
#[derive(Component, Debug, Clone)]
pub struct RemappedSurface {
    /// Material the surface was spawned with.
    pub original: Handle<Q3EnhancedMaterial>,
}

/// Bundled asset access for building remap target materials.
#[derive(bevy::ecs::system::SystemParam)]
pub struct RemapBuildParams<'w> {
    vfs_res: Option<Res<'w, MapVfsResource>>,
    settings: Res<'w, RenderSettings>,
    images: ResMut<'w, Assets<Image>>,
    materials: ResMut<'w, Assets<Q3EnhancedMaterial>>,
    animations: ResMut<'w, Q3MaterialAnimations>,
    texture_cache: ResMut<'w, TextureCache>,
    model_cache: Option<ResMut<'w, ModelMaterialCache>>,
    time: Option<Res<'w, Time>>,
}

/// Map or model source of material `id`.
fn surface_source(
    state: &ShaderRemapState,
    model_cache: Option<&ModelMaterialCache>,
    id: AssetId<Q3EnhancedMaterial>,
) -> Option<SurfaceSource> {
    if let Some((shader, has_lightmap)) = state.material_shaders.get(&id) {
        return Some(SurfaceSource {
            shader: shader.clone(),
            has_lightmap: *has_lightmap,
            model: None,
        });
    }
    let (name, key) = model_cache?.q3_source(id)?;
    Some(SurfaceSource {
        shader: normalize_shader_name(name),
        has_lightmap: false,
        model: Some(key),
    })
}

/// Shared material of a `surfaceparm nodraw` remap target: every pass draws nothing.
fn nodraw_material(settings: &RenderSettings) -> Q3EnhancedMaterial {
    let mut material = plain_q3_material(StandardMaterial::default(), settings);
    material.extension.params.flags |= Q3_FLAG_NODRAW;
    material
}

/// Builds the material of remap target `key` (a model target becomes the lightgrid variant of
/// a model template built from the target shader).
fn build_remap_target(
    build: &mut RemapBuildParams,
    shaders: &ShaderLibrary,
    key: &RemapTargetKey,
    time_offset: f32,
) -> Option<Handle<Q3EnhancedMaterial>> {
    let def = shaders.get_or_default(&key.shader);
    let settings = build.settings.clone();
    if def.is_nodraw() {
        return Some(build.materials.add(nodraw_material(&settings)));
    }
    let vfs = Arc::clone(&build.vfs_res.as_ref()?.vfs);
    let handle = if key.model.is_some() {
        build_model_shader_material(
            &def,
            &vfs,
            &settings,
            &mut build.texture_cache,
            &mut build.images,
            &mut build.materials,
            &mut build.animations,
        )
    } else {
        build_shader_material(
            &def,
            key.has_lightmap,
            &vfs,
            &settings,
            &mut build.texture_cache,
            &mut build.images,
            &mut build.materials,
            &mut build.animations,
        )
    };
    if time_offset != 0.0 {
        // The clock restarts now (`globals.time` is the wrapped elapsed time).
        let now = build
            .time
            .as_ref()
            .map_or(0.0, |t| t.elapsed_secs_wrapped());
        if let Some(mut material) = build.materials.get_mut(&handle) {
            material.extension.params.light_params.w = now;
        }
    }
    if let Some(Some(variant_key)) = key.model
        && let Some(cache) = build.model_cache.as_mut()
    {
        // Not registered as a template: remap targets must never count as originals.
        return Some(cache.q3_variant(
            &handle,
            variant_key,
            &mut build.materials,
            &mut build.animations,
        ));
    }
    Some(handle)
}

/// Re-evaluates one surface. `state` and `material` stay behind their change-detecting smart
/// pointers and are only dereferenced mutably when something actually changes (#218): a full
/// pass over every world surface must not flag the untouched ones.
fn apply_remap_to_surface(
    commands: &mut Commands,
    state: &mut ResMut<ShaderRemapState>,
    build: &mut RemapBuildParams,
    shaders: Option<&Arc<ShaderLibrary>>,
    entity: Entity,
    material: &mut Mut<MeshMaterial3d<Q3EnhancedMaterial>>,
    remapped: Option<&RemappedSurface>,
) {
    // A surface whose material is an original (map / model) material was (re)assigned by its
    // owner (spawn, model lightgrid bucket change): that is its new original.
    let current = material.0.id();
    let (original, source) =
        if let Some(source) = surface_source(state, build.model_cache.as_deref(), current) {
            (material.0.clone(), source)
        } else if let Some(remapped) = remapped
            && let Some(source) =
                surface_source(state, build.model_cache.as_deref(), remapped.original.id())
        {
            (remapped.original.clone(), source)
        } else {
            return;
        };
    let target = state.table.resolve(&source.shader);
    if target == source.shader.as_str() {
        if remapped.is_some() {
            if material.0.id() != original.id() {
                material.0 = original;
            }
            commands.entity(entity).remove::<RemappedSurface>();
        }
        return;
    }
    let time_offset = state
        .table
        .get(&source.shader)
        .map_or(0.0, |e| e.time_offset);
    let key = RemapTargetKey {
        shader: target.to_owned(),
        has_lightmap: source.has_lightmap,
        model: source.model,
        time_offset: time_offset.to_bits(),
    };

    let handle = if let Some(handle) = state.remap_materials.get(&key) {
        handle.clone()
    } else {
        let Some(shaders) = shaders else {
            return;
        };
        let Some(handle) = build_remap_target(build, shaders, &key, time_offset) else {
            return;
        };
        state.remap_materials.insert(key, handle.clone());
        handle
    };
    if remapped.is_none_or(|r| r.original.id() != original.id()) {
        commands.entity(entity).insert(RemappedSurface { original });
    }
    if material.0 != handle {
        material.0 = handle;
    }
}

/// Applies queued [`ShaderRemapEvent`]s and swaps the materials of affected surfaces (also
/// handles surfaces spawned or re-assigned while remaps are active, e.g. brush models placed by
/// the bridge, new model entities and model lightgrid variant swaps).
#[allow(clippy::type_complexity)]
pub fn apply_shader_remaps_system(
    mut commands: Commands,
    mut events: MessageReader<ShaderRemapEvent>,
    mut state: ResMut<ShaderRemapState>,
    mut build: RemapBuildParams,
    mut surfaces: ParamSet<(
        Query<
            (
                Entity,
                &mut MeshMaterial3d<Q3EnhancedMaterial>,
                Option<&RemappedSurface>,
            ),
            Changed<MeshMaterial3d<Q3EnhancedMaterial>>,
        >,
        Query<(
            Entity,
            &mut MeshMaterial3d<Q3EnhancedMaterial>,
            Option<&RemappedSurface>,
        )>,
    )>,
) {
    for event in events.read() {
        state.apply_event(event);
    }
    // Nothing to do unless the table changed, or remaps are active (newly spawned surfaces
    // must pick them up).
    let full_pass = state.dirty;
    if !full_pass && state.table.is_empty() {
        return;
    }
    if full_pass {
        // Only clear the flag when it is set: an unconditional write would flag
        // `ShaderRemapState` changed on every frame a remap is active (#218).
        state.dirty = false;
    }

    if !full_pass && surfaces.p0().is_empty() {
        return;
    }

    let shaders: Option<Arc<ShaderLibrary>> =
        build.vfs_res.as_ref().map(|r| Arc::clone(&r.shaders));
    if full_pass {
        for (entity, mut material, remapped) in &mut surfaces.p1() {
            apply_remap_to_surface(
                &mut commands,
                &mut state,
                &mut build,
                shaders.as_ref(),
                entity,
                &mut material,
                remapped,
            );
        }
    } else {
        for (entity, mut material, remapped) in &mut surfaces.p0() {
            apply_remap_to_surface(
                &mut commands,
                &mut state,
                &mut build,
                shaders.as_ref(),
                entity,
                &mut material,
                remapped,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remap_table_applies_resolves_and_reverts() {
        let mut table = ShaderRemapTable::default();
        assert!(table.apply("textures/radar/door_off.tga", "textures/radar/door_on", 1.5));
        assert_eq!(table.len(), 1);
        assert_eq!(
            table.resolve("Textures/Radar/Door_Off"),
            "textures/radar/door_on"
        );
        assert_eq!(
            table.get("textures/radar/door_off").map(|e| e.time_offset),
            Some(1.5)
        );
        // Unrelated shaders resolve to themselves.
        assert_eq!(table.resolve("textures/x/y"), "textures/x/y");
        // Re-applying the same remap is not a change.
        assert!(!table.apply("textures/radar/door_off", "textures/radar/door_on", 1.5));
        // Retargeting is a change; single hop only.
        assert!(table.apply("textures/radar/door_on", "textures/radar/door_broken", 0.0));
        assert_eq!(
            table.resolve("textures/radar/door_off"),
            "textures/radar/door_on"
        );
        // Remapping to itself or to an empty name reverts.
        assert!(table.apply("textures/radar/door_off", "textures/radar/door_off", 0.0));
        assert!(table.apply("textures/radar/door_on", "", 0.0));
        assert!(table.is_empty());
        assert!(!table.apply("textures/radar/door_on", "", 0.0));
        assert!(!table.apply("", "textures/a", 0.0));
    }

    #[derive(Resource, Default)]
    struct RemapChurn {
        state_changed: bool,
        untouched_changed: bool,
        remapped_changed: bool,
    }

    #[derive(Resource)]
    struct Surfaces {
        untouched: Entity,
        remapped: Entity,
    }

    fn record_remap_churn(
        state: Res<ShaderRemapState>,
        surfaces: Res<Surfaces>,
        materials: Query<Ref<MeshMaterial3d<Q3EnhancedMaterial>>>,
        mut churn: ResMut<RemapChurn>,
    ) {
        churn.state_changed = state.is_changed();
        churn.untouched_changed = materials.get(surfaces.untouched).unwrap().is_changed();
        churn.remapped_changed = materials.get(surfaces.remapped).unwrap().is_changed();
    }

    #[test]
    fn active_remaps_do_not_dirty_state_or_untouched_surfaces_each_frame() {
        // #218: a full pass only flags the surfaces it swaps; steady frames flag nothing.
        let mut app = App::new();
        app.add_message::<ShaderRemapEvent>()
            .init_resource::<ShaderRemapState>()
            .init_resource::<RenderSettings>()
            .init_resource::<Assets<Image>>()
            .init_resource::<Assets<Q3EnhancedMaterial>>()
            .init_resource::<Q3MaterialAnimations>()
            .init_resource::<TextureCache>()
            .init_resource::<RemapChurn>()
            .add_systems(
                Update,
                (apply_shader_remaps_system, record_remap_churn).chain(),
            );
        let id = |n: u128| {
            Handle::<Q3EnhancedMaterial>::Uuid(
                bevy::asset::uuid::Uuid::from_u128(n),
                std::marker::PhantomData,
            )
        };
        let (door_off, door_on, wall) = (id(1), id(2), id(3));
        {
            let mut state = app.world_mut().resource_mut::<ShaderRemapState>();
            state.register_material(&door_off, "textures/radar/door_off", true);
            state.register_material(&wall, "textures/radar/wall", true);
            // Pre-built target so the test needs no VFS.
            state.remap_materials.insert(
                RemapTargetKey {
                    shader: "textures/radar/door_on".to_owned(),
                    has_lightmap: true,
                    model: None,
                    time_offset: 0,
                },
                door_on.clone(),
            );
        }
        let remapped = app.world_mut().spawn(MeshMaterial3d(door_off.clone())).id();
        let untouched = app.world_mut().spawn(MeshMaterial3d(wall.clone())).id();
        app.insert_resource(Surfaces {
            untouched,
            remapped,
        });
        app.update();
        app.update();

        app.world_mut().write_message(ShaderRemapEvent::new(
            "textures/radar/door_off",
            "textures/radar/door_on",
        ));
        app.update();
        let churn = app.world().resource::<RemapChurn>();
        assert!(churn.state_changed && churn.remapped_changed);
        assert!(
            !churn.untouched_changed,
            "full pass must not flag untouched surfaces"
        );
        assert_eq!(
            app.world()
                .get::<MeshMaterial3d<Q3EnhancedMaterial>>(remapped)
                .unwrap()
                .0,
            door_on
        );

        // Remap still active: steady frames touch nothing.
        for _ in 0..3 {
            app.update();
            let churn = app.world().resource::<RemapChurn>();
            assert!(!churn.state_changed && !churn.remapped_changed && !churn.untouched_changed);
        }

        // Reverting restores the original material.
        app.world_mut()
            .write_message(ShaderRemapEvent::new("textures/radar/door_off", ""));
        app.update();
        assert_eq!(
            app.world()
                .get::<MeshMaterial3d<Q3EnhancedMaterial>>(remapped)
                .unwrap()
                .0,
            door_off
        );
        assert!(app.world().get::<RemappedSurface>(remapped).is_none());
    }

    #[test]
    fn remap_state_tracks_dirty_and_converts_cgame_remaps() {
        let mut state = ShaderRemapState::default();
        let remap = CGameShaderRemap {
            old_shader: "textures/a".into(),
            new_shader: "textures/b".into(),
            time_offset: 2.0,
        };
        state.apply_event(&ShaderRemapEvent::from(&remap));
        assert!(state.dirty);
        assert_eq!(state.table.resolve("textures/a"), "textures/b");
        state.dirty = false;
        state.clear();
        assert!(state.dirty && state.table.is_empty());
    }

    fn remap_test_app() -> App {
        let mut app = App::new();
        app.add_message::<ShaderRemapEvent>()
            .init_resource::<ShaderRemapState>()
            .init_resource::<RenderSettings>()
            .init_resource::<Assets<Image>>()
            .init_resource::<Assets<Q3EnhancedMaterial>>()
            .init_resource::<Q3MaterialAnimations>()
            .init_resource::<TextureCache>()
            .init_resource::<ModelMaterialCache>()
            .init_resource::<Time>()
            .add_systems(Update, apply_shader_remaps_system);
        app
    }

    fn material_of(app: &App, e: Entity) -> AssetId<Q3EnhancedMaterial> {
        app.world()
            .get::<MeshMaterial3d<Q3EnhancedMaterial>>(e)
            .unwrap()
            .0
            .id()
    }

    #[test]
    fn model_surfaces_follow_remaps_across_lightgrid_variant_swaps() {
        let mut app = remap_test_app();
        let settings = RenderSettings::default();
        let world = app.world_mut();
        let template = world
            .resource_mut::<Assets<Q3EnhancedMaterial>>()
            .add(plain_q3_material(StandardMaterial::default(), &settings));
        let (dark, lit) = (
            LightgridVariantKey::Flat([4, 4, 4]),
            LightgridVariantKey::Flat([28, 28, 28]),
        );
        let (dark_variant, lit_variant) =
            world.resource_scope(|world, mut cache: Mut<ModelMaterialCache>| {
                cache.insert_q3_template("models/test/flag", template.clone());
                world.resource_scope(|world, mut anims: Mut<Q3MaterialAnimations>| {
                    let mut mats = world.resource_mut::<Assets<Q3EnhancedMaterial>>();
                    (
                        cache.q3_variant(&template, dark, &mut mats, &mut anims),
                        cache.q3_variant(&template, lit, &mut mats, &mut anims),
                    )
                })
            });
        assert_ne!(dark_variant, lit_variant);
        // Pre-built targets so the test needs no VFS.
        let id = |n: u128| {
            Handle::<Q3EnhancedMaterial>::Uuid(
                bevy::asset::uuid::Uuid::from_u128(n),
                std::marker::PhantomData,
            )
        };
        let (dark_target, lit_target) = (id(10), id(11));
        {
            let mut state = world.resource_mut::<ShaderRemapState>();
            for (key, handle) in [(dark, &dark_target), (lit, &lit_target)] {
                state.remap_materials.insert(
                    RemapTargetKey {
                        shader: "models/test/flag_axis".into(),
                        has_lightmap: false,
                        model: Some(Some(key)),
                        time_offset: 0,
                    },
                    handle.clone(),
                );
            }
        }
        let flag = world.spawn(MeshMaterial3d(dark_variant.clone())).id();
        app.update();
        app.world_mut().write_message(ShaderRemapEvent::new(
            "models/test/flag",
            "models/test/flag_axis",
        ));
        app.update();
        assert_eq!(material_of(&app, flag), dark_target.id());

        // The lightgrid system swaps in another variant of the original template: the remap
        // follows with the matching target variant.
        app.world_mut()
            .get_mut::<MeshMaterial3d<Q3EnhancedMaterial>>(flag)
            .unwrap()
            .0 = lit_variant.clone();
        app.update();
        assert_eq!(material_of(&app, flag), lit_target.id());
        assert_eq!(
            app.world()
                .get::<RemappedSurface>(flag)
                .map(|r| r.original.id()),
            Some(lit_variant.id())
        );

        // Reverting restores the current original variant.
        app.world_mut()
            .write_message(ShaderRemapEvent::new("models/test/flag", ""));
        app.update();
        assert_eq!(material_of(&app, flag), lit_variant.id());
        assert!(app.world().get::<RemappedSurface>(flag).is_none());
    }

    #[test]
    fn remaps_to_nodraw_hide_and_time_offsets_restart_the_stage_clock() {
        use super::super::material::{Q3_FLAG_NODRAW, Q3EnhancedKey};
        let root = std::env::temp_dir().join(format!("etgold_remap_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("etmain")).expect("etmain dir");
        let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain"))
            .expect("mount temp VFS");
        let mut shaders = ShaderLibrary::new();
        shaders.add_script(
            r#"
            textures/test/hidden
            {
                surfaceparm nodraw
                surfaceparm nonsolid
            }
            textures/test/door_on
            {
                {
                    map textures/test/door_on.tga
                    tcMod scroll 0 1
                }
            }
            "#,
        );
        let mut app = remap_test_app();
        app.insert_resource(MapVfsResource {
            vfs: Arc::new(vfs),
            shaders: Arc::new(shaders),
        });
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_secs(5));
        let id = |n: u128| {
            Handle::<Q3EnhancedMaterial>::Uuid(
                bevy::asset::uuid::Uuid::from_u128(n),
                std::marker::PhantomData,
            )
        };
        let (crate_mat, door_mat) = (id(1), id(2));
        {
            let mut state = app.world_mut().resource_mut::<ShaderRemapState>();
            state.register_material(&crate_mat, "textures/test/crate", true);
            state.register_material(&door_mat, "textures/test/door_off", true);
        }
        let crate_surface = app.world_mut().spawn(MeshMaterial3d(crate_mat)).id();
        let door = app.world_mut().spawn(MeshMaterial3d(door_mat)).id();
        app.update();
        app.world_mut().write_message(ShaderRemapEvent::new(
            "textures/test/crate",
            "textures/test/hidden",
        ));
        app.world_mut().write_message(ShaderRemapEvent {
            old_shader: "textures/test/door_off".into(),
            new_shader: "textures/test/door_on".into(),
            time_offset: 1234.5,
        });
        app.update();

        let mats = app.world().resource::<Assets<Q3EnhancedMaterial>>();
        let hidden = mats
            .get(material_of(&app, crate_surface))
            .expect("nodraw target");
        assert_ne!(hidden.extension.params.flags & Q3_FLAG_NODRAW, 0);
        assert!(Q3EnhancedKey::from(&hidden.extension).contains(Q3EnhancedKey::NODRAW));
        let door_on = mats.get(material_of(&app, door)).expect("door target");
        // The target's clock starts when the remap is applied (`floatTime - timeOffset`).
        assert_eq!(door_on.extension.params.light_params.w, 5.0);
        assert_eq!(
            Q3EnhancedKey::from(&door_on.extension).bits & Q3EnhancedKey::NODRAW,
            0
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

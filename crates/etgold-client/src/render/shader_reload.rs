//! Embedded WGSL/WESL shader registration and opt-in live hot reload (`#45`).
//!
//! In default and release builds, every shader under `crates/etgold-client/assets/shaders/` is
//! embedded via `include_str!` and inserted into `Assets<Shader>` under its stable UUID handle
//! with zero runtime filesystem I/O.
//!
//! When the opt-in `dev-hot-reload` Cargo feature is enabled (never in release or CI builds),
//! [`ShaderHotReloadPlugin`] polls `assets/shaders/*.wgsl` on disk and updates `Assets<Shader>`
//! at the same stable `Handle<Shader>` UUID whenever a shader changes — including re-composing
//! `q3_foliage_sway.wgsl` whenever either `q3_foliage_sway.wgsl` or `q3_enhanced.wgsl` is edited.
//! If a reloaded shader fails to compile in Bevy's `PipelineCache`, Bevy logs the naga/WESL error
//! and this module restores the last known good shader automatically without panicking.

use std::borrow::Cow;
#[cfg(any(feature = "dev-hot-reload", test))]
use std::collections::{HashMap, HashSet};
#[cfg(any(feature = "dev-hot-reload", test))]
use std::path::{Path, PathBuf};
#[cfg(any(feature = "dev-hot-reload", test))]
use std::sync::{Arc, Mutex};
#[cfg(feature = "dev-hot-reload")]
use std::time::Instant;
#[cfg(any(feature = "dev-hot-reload", test))]
use std::time::{Duration, SystemTime};

#[cfg(any(feature = "dev-hot-reload", test))]
use bevy::asset::AssetId;
use bevy::prelude::*;
#[cfg(feature = "dev-hot-reload")]
use bevy::render::render_resource::{CachedPipelineState, PipelineCache, PipelineDescriptor};
#[cfg(feature = "dev-hot-reload")]
use bevy::render::{Render, RenderApp, RenderSystems};
#[cfg(feature = "dev-hot-reload")]
use bevy::shader::ShaderCacheError;

/// All 19 WGSL/WESL shader files under `crates/etgold-client/assets/shaders/`.
pub const ALL_CLIENT_SHADER_FILES: [&str; 19] = [
    "contact_shadows.wgsl",
    "crosshair.wgsl",
    "crt_monitor.wgsl",
    "egw_grass.wgsl",
    "egw_impostor.wgsl",
    "egw_terrain.wgsl",
    "et_clouds.wgsl",
    "light_beam.wgsl",
    "mdm_skinned.wgsl",
    "night_lighting.wgsl",
    "q3_enhanced.wgsl",
    "q3_foliage_sway.wgsl",
    "q3_prepass.wgsl",
    "q3_sky.wgsl",
    "scope_reticle.wgsl",
    "soft_particle_depth.wgsl",
    "sorted_smoke.wgsl",
    "sun_effects.wgsl",
    "underwater_ripple.wgsl",
];

/// Environment variable overriding the watched shader directory in `dev-hot-reload` builds.
#[cfg(any(feature = "dev-hot-reload", test))]
pub const SHADER_DIR_ENV_VAR: &str = "ETGOLD_SHADER_DIR";

/// Poll interval for checking `assets/shaders/*.wgsl` edits on disk.
#[cfg(feature = "dev-hot-reload")]
const HOT_RELOAD_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Window after a file's mtime during which we still re-read and hash its content even if
/// `(mtime, len)` matches, catching rapid same-length edits on coarse-timestamp filesystems.
#[cfg(any(feature = "dev-hot-reload", test))]
const COARSE_MTIME_WINDOW: Duration = Duration::from_secs(2);

/// Shader source dialect passed to Bevy's [`Shader`] constructor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShaderKind {
    /// WESL shader (`Shader::from_wesl`, used by 3D, post-process, and VFX shaders).
    Wesl,
    /// Plain WGSL shader (`Shader::from_wgsl`, used by UI materials).
    Wgsl,
}

/// Composes a shader from its primary `.wgsl` file and an auxiliary dependency `.wgsl` file
/// (for example `q3_foliage_sway.wgsl` splicing material uniform structs from `q3_enhanced.wgsl`).
pub type ComposedShaderFn = fn(primary: &str, dependency: &str) -> Option<String>;

/// Descriptor for a shader composed from two embedded `.wgsl` source files.
#[derive(Clone, Copy)]
pub struct ComposedShaderSpec {
    /// File name of the primary shader under `assets/shaders/`.
    pub primary_file_name: &'static str,
    /// File name of the dependency shader under `assets/shaders/`.
    pub dependency_file_name: &'static str,
    /// Embedded asset path passed to Bevy's [`Shader`] constructor.
    pub embedded_path: &'static str,
    /// Shader source dialect ([`ShaderKind::Wesl`] or [`ShaderKind::Wgsl`]).
    pub kind: ShaderKind,
    /// Embedded primary shader source (`include_str!`).
    pub embedded_primary: &'static str,
    /// Embedded dependency shader source (`include_str!`).
    pub embedded_dependency: &'static str,
    /// Composition function splicing `dependency` into `primary`.
    pub compose: ComposedShaderFn,
}

/// Construct a Bevy [`Shader`] asset using the exact dialect and asset path expected by pipelines.
#[must_use]
pub fn build_shader(
    kind: ShaderKind,
    source: impl Into<Cow<'static, str>>,
    asset_path: &str,
) -> Shader {
    match kind {
        ShaderKind::Wesl => Shader::from_wesl(source, asset_path),
        ShaderKind::Wgsl => Shader::from_wgsl(source, asset_path),
    }
}

/// Register a single embedded shader into `Assets<Shader>` under its stable UUID handle.
///
/// In default/release builds this inserts the `include_str!` source and does nothing else (zero
/// filesystem I/O, zero extra resources). With `--features dev-hot-reload`, it also records the
/// shader in [`ShaderReloadRegistry`] so edits to `assets/shaders/<file_name>` hot-reload live.
pub fn register_embedded_shader(
    app: &mut App,
    handle: &Handle<Shader>,
    file_name: &'static str,
    embedded_path: &'static str,
    kind: ShaderKind,
    embedded_source: &'static str,
) {
    if let Some(mut shaders) = app.world_mut().get_resource_mut::<Assets<Shader>>() {
        let _ = shaders.insert(handle, build_shader(kind, embedded_source, embedded_path));
    }
    #[cfg(feature = "dev-hot-reload")]
    {
        app.world_mut()
            .get_resource_or_init::<ShaderReloadRegistry>()
            .register_direct(
                handle.clone(),
                file_name,
                embedded_path,
                kind,
                embedded_source,
            );
    }
    #[cfg(not(feature = "dev-hot-reload"))]
    let _ = file_name;
}

/// Register a composed embedded shader (such as `q3_foliage_sway.wgsl` + `q3_enhanced.wgsl`)
/// into `Assets<Shader>` under its stable UUID handle.
///
/// With `--features dev-hot-reload`, edits to either `spec.primary_file_name` or
/// `spec.dependency_file_name` re-run `spec.compose` and update `Assets<Shader>` live.
pub fn register_composed_shader(app: &mut App, handle: &Handle<Shader>, spec: ComposedShaderSpec) {
    if let Some(source) = (spec.compose)(spec.embedded_primary, spec.embedded_dependency) {
        if let Some(mut shaders) = app.world_mut().get_resource_mut::<Assets<Shader>>() {
            let _ = shaders.insert(handle, build_shader(spec.kind, source, spec.embedded_path));
        }
    } else {
        error!(
            "failed to compose embedded shader {} with {}",
            spec.primary_file_name, spec.dependency_file_name
        );
    }
    #[cfg(feature = "dev-hot-reload")]
    {
        app.world_mut()
            .get_resource_or_init::<ShaderReloadRegistry>()
            .register_composed(handle.clone(), spec);
    }
}

#[cfg(any(feature = "dev-hot-reload", test))]
fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Resolve the on-disk shader directory for `dev-hot-reload`.
///
/// Checks `ETGOLD_SHADER_DIR` first, then `<CARGO_MANIFEST_DIR>/assets/shaders`, then relative
/// workspace paths (`crates/etgold-client/assets/shaders`, `assets/shaders`).
#[cfg(any(feature = "dev-hot-reload", test))]
#[must_use]
pub fn resolve_shader_dir() -> Option<PathBuf> {
    let env_override = std::env::var(SHADER_DIR_ENV_VAR)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from);
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    resolve_shader_dir_from(env_override.as_deref(), &manifest_dir)
}

#[cfg(any(feature = "dev-hot-reload", test))]
#[must_use]
fn resolve_shader_dir_from(env_override: Option<&Path>, manifest_dir: &Path) -> Option<PathBuf> {
    if let Some(dir) = env_override {
        return dir.is_dir().then(|| dir.to_path_buf());
    }
    let candidates = [
        manifest_dir.join("assets/shaders"),
        PathBuf::from("crates/etgold-client/assets/shaders"),
        PathBuf::from("assets/shaders"),
    ];
    candidates.into_iter().find(|path| path.is_dir())
}

#[cfg(any(feature = "dev-hot-reload", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileMeta {
    modified: Option<SystemTime>,
    len: u64,
}

#[cfg(any(feature = "dev-hot-reload", test))]
#[derive(Debug, Clone)]
struct TrackedFile {
    /// Latest valid non-empty source text (initially the embedded `include_str!` source).
    current_source: String,
    /// Hash of the latest disk content inspected (including empty or broken files so we do not
    /// re-trigger reloads or spam warnings until the developer saves a new edit).
    last_seen_disk_hash: u64,
    /// Last observed filesystem metadata (`None` before first successful `metadata` call).
    last_meta: Option<FileMeta>,
    /// Whether a missing-file warning has already been logged for this file.
    warned_missing: bool,
}

#[cfg(any(feature = "dev-hot-reload", test))]
#[derive(Clone)]
enum ShaderSourceSpec {
    Direct {
        file_name: &'static str,
    },
    Composed {
        primary_file_name: &'static str,
        dependency_file_name: &'static str,
        compose: ComposedShaderFn,
    },
}

#[cfg(any(feature = "dev-hot-reload", test))]
#[derive(Clone)]
struct ShaderEntry {
    handle: Handle<Shader>,
    embedded_path: &'static str,
    kind: ShaderKind,
    spec: ShaderSourceSpec,
    /// Last source text confirmed to compile (starts as the embedded source).
    last_good_source: String,
    /// Candidate source text awaiting render-world compile verification, if a reload is in flight.
    pending_source: Option<String>,
}

#[cfg(any(feature = "dev-hot-reload", test))]
impl ShaderEntry {
    fn display_name(&self) -> &'static str {
        match self.spec {
            ShaderSourceSpec::Direct { file_name } => file_name,
            ShaderSourceSpec::Composed {
                primary_file_name, ..
            } => primary_file_name,
        }
    }
}

/// Shared feedback channel between the render world's `PipelineCache` and the main-world shader
/// hot-reload watcher.
#[cfg(any(feature = "dev-hot-reload", test))]
#[derive(Resource, Clone, Default)]
pub(crate) struct ShaderReloadFeedback {
    inner: Arc<Mutex<ShaderReloadFeedbackInner>>,
}

#[cfg(any(feature = "dev-hot-reload", test))]
#[derive(Default)]
struct ShaderReloadFeedbackInner {
    /// Monotonic count of completed render-world `Cleanup` passes.
    completed_frames: u64,
    /// Pending reloaded shaders mapped to the minimum `completed_frames` at which the render
    /// world may judge their pipeline state (avoids pipelined-rendering races with frame `N - 1`).
    pending: HashMap<AssetId<Shader>, u64>,
    /// Shader asset IDs whose pipeline entered a terminal shader compile error.
    failed: HashSet<AssetId<Shader>>,
    /// Shader asset IDs whose active pipelines all reached `CachedPipelineState::Ok`.
    succeeded: HashSet<AssetId<Shader>>,
}

#[cfg(any(feature = "dev-hot-reload", test))]
impl ShaderReloadFeedback {
    fn mark_pending(&self, id: AssetId<Shader>) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        // Wait for at least two completed render frames so pipelined extraction + queueing of the
        // modified shader has definitely run before we inspect pipeline states.
        let min_check_frame = state.completed_frames.saturating_add(2);
        state.failed.remove(&id);
        state.succeeded.remove(&id);
        state.pending.insert(id, min_check_frame);
    }

    fn take_results(&self) -> (HashSet<AssetId<Shader>>, HashSet<AssetId<Shader>>) {
        let Ok(mut state) = self.inner.lock() else {
            return (HashSet::new(), HashSet::new());
        };
        (
            std::mem::take(&mut state.failed),
            std::mem::take(&mut state.succeeded),
        )
    }

    #[cfg(test)]
    fn is_pending(&self, id: AssetId<Shader>) -> bool {
        self.inner
            .lock()
            .is_ok_and(|state| state.pending.contains_key(&id))
    }

    #[cfg(test)]
    fn record_failed(&self, id: AssetId<Shader>) {
        if let Ok(mut state) = self.inner.lock() {
            state.pending.remove(&id);
            state.succeeded.remove(&id);
            state.failed.insert(id);
        }
    }

    #[cfg(test)]
    fn record_succeeded(&self, id: AssetId<Shader>) {
        if let Ok(mut state) = self.inner.lock() {
            state.pending.remove(&id);
            state.failed.remove(&id);
            state.succeeded.insert(id);
        }
    }
}

/// Registry of watched client shaders and their last known good sources.
#[cfg(any(feature = "dev-hot-reload", test))]
#[derive(Resource, Default)]
pub struct ShaderReloadRegistry {
    files: HashMap<&'static str, TrackedFile>,
    entries: Vec<ShaderEntry>,
    #[cfg(feature = "dev-hot-reload")]
    shader_dir: Option<PathBuf>,
    #[cfg(feature = "dev-hot-reload")]
    last_poll: Option<Instant>,
}

#[cfg(any(feature = "dev-hot-reload", test))]
impl ShaderReloadRegistry {
    /// Register a direct 1:1 `.wgsl` file -> `Handle<Shader>` mapping.
    pub fn register_direct(
        &mut self,
        handle: Handle<Shader>,
        file_name: &'static str,
        embedded_path: &'static str,
        kind: ShaderKind,
        embedded_source: &'static str,
    ) {
        self.ensure_tracked_file(file_name, embedded_source);
        self.upsert_entry(ShaderEntry {
            handle,
            embedded_path,
            kind,
            spec: ShaderSourceSpec::Direct { file_name },
            last_good_source: embedded_source.to_string(),
            pending_source: None,
        });
    }

    /// Register a composed shader (primary `.wgsl` + dependency `.wgsl`).
    pub fn register_composed(&mut self, handle: Handle<Shader>, spec: ComposedShaderSpec) {
        self.ensure_tracked_file(spec.primary_file_name, spec.embedded_primary);
        self.ensure_tracked_file(spec.dependency_file_name, spec.embedded_dependency);
        let initial_good =
            (spec.compose)(spec.embedded_primary, spec.embedded_dependency).unwrap_or_default();
        self.upsert_entry(ShaderEntry {
            handle,
            embedded_path: spec.embedded_path,
            kind: spec.kind,
            spec: ShaderSourceSpec::Composed {
                primary_file_name: spec.primary_file_name,
                dependency_file_name: spec.dependency_file_name,
                compose: spec.compose,
            },
            last_good_source: initial_good,
            pending_source: None,
        });
    }

    fn ensure_tracked_file(&mut self, file_name: &'static str, embedded_source: &'static str) {
        self.files.entry(file_name).or_insert_with(|| TrackedFile {
            current_source: embedded_source.to_string(),
            last_seen_disk_hash: hash_bytes(embedded_source.as_bytes()),
            last_meta: None,
            warned_missing: false,
        });
    }

    fn upsert_entry(&mut self, entry: ShaderEntry) {
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|existing| existing.handle.id() == entry.handle.id())
        {
            *existing = entry;
        } else {
            self.entries.push(entry);
        }
    }

    /// Apply render-world pipeline compilation feedback: advance `last_good_source` on success or
    /// restore the previous known good shader into `Assets<Shader>` on compilation error.
    ///
    /// Returns the number of shaders rolled back to their last known good source.
    pub(crate) fn apply_feedback(
        &mut self,
        shaders: &mut Assets<Shader>,
        feedback: &ShaderReloadFeedback,
    ) -> usize {
        let (failed, succeeded) = feedback.take_results();
        if failed.is_empty() && succeeded.is_empty() {
            return 0;
        }

        let mut rolled_back = 0;
        for entry in &mut self.entries {
            let id = entry.handle.id();
            if failed.contains(&id) {
                if entry.pending_source.take().is_some() && !entry.last_good_source.is_empty() {
                    warn!(
                        "shader hot reload failed for {}; restoring last known good shader",
                        entry.display_name()
                    );
                    let _ = shaders.insert(
                        &entry.handle,
                        build_shader(
                            entry.kind,
                            entry.last_good_source.clone(),
                            entry.embedded_path,
                        ),
                    );
                    rolled_back += 1;
                }
            } else if succeeded.contains(&id)
                && let Some(validated) = entry.pending_source.take()
            {
                entry.last_good_source = validated;
                info!(
                    "shader hot reload compiled cleanly: {}",
                    entry.display_name()
                );
            }
        }
        rolled_back
    }

    /// Poll `dir` once for changes to any tracked `.wgsl` file, updating `Assets<Shader>` in place
    /// under each shader's stable UUID handle.
    ///
    /// Empty, whitespace-only, unreadable, or missing files are ignored without panicking so
    /// mid-save editor writes never tear down valid pipelines.
    ///
    /// Returns the number of `Shader` assets updated.
    pub(crate) fn poll_dir(
        &mut self,
        dir: &Path,
        shaders: &mut Assets<Shader>,
        feedback: &ShaderReloadFeedback,
    ) -> usize {
        let _ = self.apply_feedback(shaders, feedback);

        let mut changed_files: HashSet<&'static str> = HashSet::new();
        for (&file_name, tracked) in &mut self.files {
            let path = dir.join(file_name);
            let meta = match std::fs::metadata(&path) {
                Ok(meta) => {
                    tracked.warned_missing = false;
                    FileMeta {
                        modified: meta.modified().ok(),
                        len: meta.len(),
                    }
                }
                Err(err) => {
                    if !tracked.warned_missing {
                        warn!(
                            "shader hot reload: cannot stat {} ({err}); keeping embedded shader",
                            path.display()
                        );
                        tracked.warned_missing = true;
                    }
                    continue;
                }
            };

            let recently_modified = meta.modified.is_none_or(|modified| {
                SystemTime::now()
                    .duration_since(modified)
                    .map_or(true, |age| age < COARSE_MTIME_WINDOW)
            });
            if tracked.last_meta == Some(meta) && !recently_modified {
                continue;
            }

            let content = match std::fs::read_to_string(&path) {
                Ok(content) => content,
                Err(err) => {
                    debug!(
                        "shader hot reload: transient read error for {} ({err}); retrying",
                        path.display()
                    );
                    continue;
                }
            };

            tracked.last_meta = Some(meta);
            let content_hash = hash_bytes(content.as_bytes());
            if content_hash == tracked.last_seen_disk_hash {
                continue;
            }
            tracked.last_seen_disk_hash = content_hash;

            if content.trim().is_empty() {
                warn!(
                    "shader hot reload: ignoring empty shader file {} (keeping previous shader)",
                    path.display()
                );
                continue;
            }

            tracked.current_source = content;
            changed_files.insert(file_name);
        }

        if changed_files.is_empty() {
            return 0;
        }

        let mut reloaded = 0;
        for entry in &mut self.entries {
            let new_source = match entry.spec {
                ShaderSourceSpec::Direct { file_name } => {
                    if !changed_files.contains(file_name) {
                        continue;
                    }
                    self.files
                        .get(file_name)
                        .map(|tracked| tracked.current_source.clone())
                }
                ShaderSourceSpec::Composed {
                    primary_file_name,
                    dependency_file_name,
                    compose,
                } => {
                    if !changed_files.contains(primary_file_name)
                        && !changed_files.contains(dependency_file_name)
                    {
                        continue;
                    }
                    let Some(primary) = self.files.get(primary_file_name) else {
                        continue;
                    };
                    let Some(dependency) = self.files.get(dependency_file_name) else {
                        continue;
                    };
                    match compose(&primary.current_source, &dependency.current_source) {
                        Some(composed) => Some(composed),
                        None => {
                            error!(
                                "shader hot reload: failed to compose {primary_file_name} with \
                                 {dependency_file_name}; keeping previous shader"
                            );
                            continue;
                        }
                    }
                }
            };

            let Some(new_source) = new_source else {
                continue;
            };

            let _ = shaders.insert(
                &entry.handle,
                build_shader(entry.kind, new_source.clone(), entry.embedded_path),
            );
            entry.pending_source = Some(new_source);
            feedback.mark_pending(entry.handle.id());
            info!("hot-reloaded shader {}", entry.display_name());
            reloaded += 1;
        }

        reloaded
    }

    #[cfg(test)]
    fn watched_file_names(&self) -> HashSet<&'static str> {
        self.files.keys().copied().collect()
    }
}

/// Bevy plugin enabling live WGSL/WESL shader hot reload when compiled with
/// `--features dev-hot-reload`.
#[cfg(feature = "dev-hot-reload")]
#[derive(Debug, Default, Clone, Copy)]
pub struct ShaderHotReloadPlugin;

#[cfg(feature = "dev-hot-reload")]
impl Plugin for ShaderHotReloadPlugin {
    fn build(&self, app: &mut App) {
        let shader_dir = resolve_shader_dir();
        if let Some(ref dir) = shader_dir {
            info!(
                "WGSL shader hot reload enabled; watching {} every {} ms",
                dir.display(),
                HOT_RELOAD_POLL_INTERVAL.as_millis()
            );
        } else {
            warn!(
                "WGSL shader hot reload enabled, but no assets/shaders directory was found \
                 (set {SHADER_DIR_ENV_VAR}=/path/to/assets/shaders); keeping embedded shaders"
            );
        }

        {
            let mut registry = app
                .world_mut()
                .get_resource_or_init::<ShaderReloadRegistry>();
            registry.shader_dir = shader_dir;
        }

        let feedback = ShaderReloadFeedback::default();
        app.insert_resource(feedback.clone())
            .add_systems(Update, poll_hot_reloaded_shaders_system);

        if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
            render_app.insert_resource(feedback).add_systems(
                Render,
                observe_hot_reloaded_shaders_system.in_set(RenderSystems::Cleanup),
            );
        }
    }
}

/// Main-world system applying render-world compile feedback every frame and polling
/// `assets/shaders` every [`HOT_RELOAD_POLL_INTERVAL`].
#[cfg(feature = "dev-hot-reload")]
fn poll_hot_reloaded_shaders_system(
    mut registry: ResMut<ShaderReloadRegistry>,
    mut shaders: ResMut<Assets<Shader>>,
    feedback: Res<ShaderReloadFeedback>,
) {
    let _ = registry.apply_feedback(&mut shaders, &feedback);

    let now = Instant::now();
    if let Some(last) = registry.last_poll
        && now.duration_since(last) < HOT_RELOAD_POLL_INTERVAL
    {
        return;
    }
    registry.last_poll = Some(now);

    let Some(dir) = registry.shader_dir.clone() else {
        return;
    };
    let _ = registry.poll_dir(&dir, &mut shaders, &feedback);
}

#[cfg(feature = "dev-hot-reload")]
fn visit_pipeline_shaders(descriptor: &PipelineDescriptor, mut visit: impl FnMut(AssetId<Shader>)) {
    match descriptor {
        PipelineDescriptor::RenderPipelineDescriptor(desc) => {
            visit(desc.vertex.shader.id());
            if let Some(fragment) = &desc.fragment {
                visit(fragment.shader.id());
            }
        }
        PipelineDescriptor::ComputePipelineDescriptor(desc) => {
            visit(desc.shader.id());
        }
        PipelineDescriptor::MeshPipelineDescriptor(desc) => {
            visit(desc.mesh.shader.id());
            if let Some(task) = &desc.task {
                visit(task.shader.id());
            }
            if let Some(fragment) = &desc.fragment {
                visit(fragment.shader.id());
            }
        }
    }
}

/// Render-world (`Cleanup`) system inspecting `PipelineCache` for any hot-reloaded shader that
/// failed to compile (signaling rollback) or finished compiling cleanly (confirming it).
#[cfg(feature = "dev-hot-reload")]
fn observe_hot_reloaded_shaders_system(
    cache: Res<PipelineCache>,
    feedback: Res<ShaderReloadFeedback>,
) {
    let Ok(mut state) = feedback.inner.lock() else {
        return;
    };
    state.completed_frames = state.completed_frames.saturating_add(1);
    if state.pending.is_empty() {
        return;
    }

    let current_frame = state.completed_frames;
    let ready_ids: HashSet<AssetId<Shader>> = state
        .pending
        .iter()
        .filter_map(|(&id, &min_frame)| (current_frame >= min_frame).then_some(id))
        .collect();
    if ready_ids.is_empty() {
        return;
    }

    let mut saw_ok: HashSet<AssetId<Shader>> = HashSet::new();
    let mut saw_in_flight: HashSet<AssetId<Shader>> = HashSet::new();
    let mut saw_err: HashSet<AssetId<Shader>> = HashSet::new();

    for cached in cache.pipelines() {
        let mut matched: Vec<AssetId<Shader>> = Vec::new();
        visit_pipeline_shaders(&cached.descriptor, |id| {
            if ready_ids.contains(&id) && !matched.contains(&id) {
                matched.push(id);
            }
        });
        if matched.is_empty() {
            continue;
        }
        match &cached.state {
            CachedPipelineState::Ok(_) => saw_ok.extend(matched),
            CachedPipelineState::Queued
            | CachedPipelineState::Creating(_)
            | CachedPipelineState::Err(
                ShaderCacheError::ShaderNotLoaded(_)
                | ShaderCacheError::ShaderImportNotYetAvailable,
            ) => saw_in_flight.extend(matched),
            CachedPipelineState::Err(
                ShaderCacheError::ProcessShaderError(_) | ShaderCacheError::CreateShaderModule(_),
            ) => saw_err.extend(matched),
        }
    }

    for id in saw_err {
        state.pending.remove(&id);
        state.succeeded.remove(&id);
        state.failed.insert(id);
    }
    for id in saw_ok {
        if !saw_in_flight.contains(&id) && !state.failed.contains(&id) {
            state.pending.remove(&id);
            state.succeeded.insert(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use bevy::asset::uuid_handle;
    use bevy::shader::Source;

    use super::*;

    struct TestTempDir {
        path: PathBuf,
    }

    impl TestTempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "etgold-shader-reload-{label}-{}-{seq}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).expect("create temp shader dir");
            Self { path }
        }

        fn write(&self, file_name: &str, contents: &str) {
            std::fs::write(self.path.join(file_name), contents).expect("write temp shader");
        }

        fn remove(&self, file_name: &str) {
            let _ = std::fs::remove_file(self.path.join(file_name));
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    const TEST_HANDLE_A: Handle<Shader> = uuid_handle!("e7601d00-93a1-4b22-8f64-000000009901");
    const TEST_HANDLE_B: Handle<Shader> = uuid_handle!("e7601d00-93a1-4b22-8f64-000000009902");

    const ENHANCED_V1: &str = "struct Q3EnhancedUniform {\n    v1: f32,\n}\n\n\
                               struct Q3FogVolume {\n    a: f32,\n}\n\n\
                               struct Q3StageExt {\n    a: f32,\n}\n\n\
                               struct Q3StageLayer {\n    a: f32,\n}\n\n\
                               struct Q3EnhancedBindings {\n    a: f32,\n}\n";
    const FOLIAGE_V1: &str = "//#Q3_MATERIAL_STRUCTS\nfn sway_v1() {}\n";

    fn minimal_q3_enhanced(tag: &str) -> String {
        format!(
            "struct Q3EnhancedUniform {{\n    {tag}: f32,\n}}\n\n\
             struct Q3FogVolume {{\n    a: f32,\n}}\n\n\
             struct Q3StageExt {{\n    a: f32,\n}}\n\n\
             struct Q3StageLayer {{\n    a: f32,\n}}\n\n\
             struct Q3EnhancedBindings {{\n    a: f32,\n}}\n"
        )
    }

    fn minimal_foliage_body(tag: &str) -> String {
        format!("//#Q3_MATERIAL_STRUCTS\nfn sway_{tag}() {{}}\n")
    }

    #[test]
    fn all_disk_wgsl_files_are_listed_in_all_client_shader_files() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/shaders");
        let mut disk_files: Vec<String> = std::fs::read_dir(&dir)
            .expect("read assets/shaders directory")
            .filter_map(|entry| {
                let path = entry.ok()?.path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("wgsl") {
                    return None;
                }
                Some(path.file_name()?.to_string_lossy().into_owned())
            })
            .collect();
        disk_files.sort();

        let mut expected: Vec<String> = ALL_CLIENT_SHADER_FILES
            .iter()
            .map(|&name| name.to_string())
            .collect();
        expected.sort();

        assert_eq!(disk_files, expected);
        assert_eq!(disk_files.len(), ALL_CLIENT_SHADER_FILES.len());
    }

    #[test]
    fn all_client_shaders_register_cleanly_with_embedded_sources() {
        let mut app = App::new();
        app.init_resource::<Assets<Shader>>();

        crate::render::register_core_render_shaders(&mut app);
        crate::render::characters::register_mdm_skinned_shader(&mut app);
        crate::render::egw_world::terrain_material::register_egw_terrain_shader(&mut app);
        crate::render::egw_world::impostor::register_egw_impostor_shader(&mut app);
        crate::render::egw_world::grass::register_egw_grass_shader(&mut app);
        crate::render::sun_effects::register_sun_effects_shader(&mut app);
        crate::render::night::register_night_lighting_shader(&mut app);
        crate::render::visual_lab::crt::register_crt_monitor_shader(&mut app);
        crate::render::visual_lab::underwater::register_underwater_ripple_shader(&mut app);
        crate::render::visual_lab::contact_shadows::register_contact_shadows_shader(&mut app);
        crate::vfx::soft_particles::register_soft_particle_depth_shader(&mut app);
        crate::vfx::sorted_smoke::register_sorted_smoke_shader(&mut app);
        crate::ui::overlays::register_scope_reticle_shader(&mut app);
        crate::ui::menu_backdrop::register_et_clouds_shader(&mut app);
        crate::ui::crosshair::register_crosshair_shader(&mut app);

        let shaders = app.world().resource::<Assets<Shader>>();
        let wesl_handles = [
            &crate::render::material::Q3_ENHANCED_SHADER_HANDLE,
            &crate::render::material::Q3_PREPASS_SHADER_HANDLE,
            &crate::render::visual_lab::Q3_FOLIAGE_SWAY_SHADER_HANDLE,
            &crate::render::sky::Q3_SKY_SHADER_HANDLE,
            &crate::render::light_beams::LIGHT_BEAM_SHADER_HANDLE,
            &crate::render::characters::MDM_SKINNED_SHADER_HANDLE,
            &crate::render::egw_world::terrain_material::EGW_TERRAIN_SHADER_HANDLE,
            &crate::render::egw_world::impostor::EGW_IMPOSTOR_SHADER_HANDLE,
            &crate::render::sun_effects::SUN_EFFECTS_SHADER_HANDLE,
            &crate::render::night::NIGHT_LIGHTING_SHADER_HANDLE,
            &crate::render::visual_lab::crt::CRT_MONITOR_SHADER_HANDLE,
            &crate::render::visual_lab::underwater::UNDERWATER_RIPPLE_SHADER_HANDLE,
            &crate::render::visual_lab::contact_shadows::CONTACT_SHADOWS_SHADER_HANDLE,
            &crate::vfx::soft_particles::SOFT_PARTICLE_DEPTH_SHADER_HANDLE,
            &crate::vfx::sorted_smoke::SORTED_SMOKE_SHADER_HANDLE,
        ];
        for handle in wesl_handles {
            let shader = shaders.get(handle).expect("WESL shader registered");
            assert!(matches!(shader.source, Source::Wesl(_)));
            assert!(!shader.source.as_str().trim().is_empty());
        }

        let wgsl_handles = [
            &crate::ui::overlays::SCOPE_RETICLE_SHADER_HANDLE,
            &crate::ui::menu_backdrop::ET_CLOUDS_SHADER_HANDLE,
            &crate::ui::crosshair::CROSSHAIR_SHADER_HANDLE,
        ];
        for handle in wgsl_handles {
            let shader = shaders.get(handle).expect("WGSL shader registered");
            assert!(matches!(shader.source, Source::Wgsl(_)));
            assert!(!shader.source.as_str().trim().is_empty());
        }

        // Verify q3_foliage_sway.wgsl and q3_prepass.wgsl have spliced Q3Enhanced material structs
        // and no raw marker.
        for handle in [
            &crate::render::visual_lab::Q3_FOLIAGE_SWAY_SHADER_HANDLE,
            &crate::render::material::Q3_PREPASS_SHADER_HANDLE,
        ] {
            let shader = shaders.get(handle).expect("composed shader registered");
            assert!(
                shader
                    .source
                    .as_str()
                    .contains("struct Q3EnhancedUniform {")
            );
            assert!(!shader.source.as_str().contains("//#Q3_MATERIAL_STRUCTS"));
        }

        #[cfg(feature = "dev-hot-reload")]
        {
            let registry = app.world().resource::<ShaderReloadRegistry>();
            let watched = registry.watched_file_names();
            let expected: HashSet<&'static str> = ALL_CLIENT_SHADER_FILES.into_iter().collect();
            assert_eq!(watched, expected);
        }

        #[cfg(not(feature = "dev-hot-reload"))]
        {
            assert!(!app.world().contains_resource::<ShaderReloadRegistry>());
        }
    }

    #[test]
    fn hot_reload_detects_edits_and_ignores_unchanged_files() {
        let dir = TestTempDir::new("direct");
        let initial = "fn frag_v1() -> vec4<f32> { return vec4<f32>(1.0); }";
        dir.write("q3_sky.wgsl", initial);

        let mut shaders = Assets::<Shader>::default();
        let _ = shaders.insert(
            &TEST_HANDLE_A,
            build_shader(
                ShaderKind::Wesl,
                initial,
                "embedded://etgold_client/q3_sky.wesl",
            ),
        );

        let mut registry = ShaderReloadRegistry::default();
        registry.register_direct(
            TEST_HANDLE_A,
            "q3_sky.wgsl",
            "embedded://etgold_client/q3_sky.wesl",
            ShaderKind::Wesl,
            initial,
        );
        let feedback = ShaderReloadFeedback::default();

        // Identical content on disk does not trigger a reload.
        assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 0);
        assert!(!feedback.is_pending(TEST_HANDLE_A.id()));

        // Editing the file updates Assets<Shader> under the exact same stable UUID handle.
        let edited = "fn frag_v2() -> vec4<f32> { return vec4<f32>(0.5); }";
        dir.write("q3_sky.wgsl", edited);
        assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 1);
        assert!(feedback.is_pending(TEST_HANDLE_A.id()));
        assert_eq!(shaders.get(&TEST_HANDLE_A).unwrap().source.as_str(), edited);

        // Polling again without further edits is a no-op.
        assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 0);
    }

    #[test]
    fn hot_reload_ignores_empty_whitespace_and_missing_files_without_panicking() {
        let dir = TestTempDir::new("guards");
        let initial = "fn ok() -> f32 { return 1.0; }";

        let mut shaders = Assets::<Shader>::default();
        let _ = shaders.insert(
            &TEST_HANDLE_A,
            build_shader(
                ShaderKind::Wgsl,
                initial,
                "embedded://etgold_client/crosshair.wgsl",
            ),
        );

        let mut registry = ShaderReloadRegistry::default();
        registry.register_direct(
            TEST_HANDLE_A,
            "crosshair.wgsl",
            "embedded://etgold_client/crosshair.wgsl",
            ShaderKind::Wgsl,
            initial,
        );
        let feedback = ShaderReloadFeedback::default();

        // Missing file on disk keeps embedded shader.
        assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 0);
        assert_eq!(
            shaders.get(&TEST_HANDLE_A).unwrap().source.as_str(),
            initial
        );

        // Empty file (mid-save truncation) is ignored and keeps previous shader.
        dir.write("crosshair.wgsl", "");
        assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 0);
        assert_eq!(
            shaders.get(&TEST_HANDLE_A).unwrap().source.as_str(),
            initial
        );

        // Whitespace-only file is also ignored.
        dir.write("crosshair.wgsl", "   \n\t  \n");
        assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 0);
        assert_eq!(
            shaders.get(&TEST_HANDLE_A).unwrap().source.as_str(),
            initial
        );

        // Deleting and recreating with valid source reloads cleanly.
        dir.remove("crosshair.wgsl");
        assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 0);

        let recovered = "fn ok_v2() -> f32 { return 2.0; }";
        dir.write("crosshair.wgsl", recovered);
        assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 1);
        assert_eq!(
            shaders.get(&TEST_HANDLE_A).unwrap().source.as_str(),
            recovered
        );
    }

    #[test]
    fn hot_reload_recomposes_foliage_sway_when_either_file_changes() {
        let dir = TestTempDir::new("foliage");
        dir.write("q3_enhanced.wgsl", ENHANCED_V1);
        dir.write("q3_foliage_sway.wgsl", FOLIAGE_V1);

        let mut shaders = Assets::<Shader>::default();
        let initial_sway = crate::render::visual_lab::foliage_sway_shader_source_with_body(
            FOLIAGE_V1,
            ENHANCED_V1,
        )
        .expect("compose initial sway");
        let _ = shaders.insert(
            &TEST_HANDLE_A,
            build_shader(
                ShaderKind::Wesl,
                ENHANCED_V1,
                "embedded://etgold_client/q3_enhanced.wesl",
            ),
        );
        let _ = shaders.insert(
            &TEST_HANDLE_B,
            build_shader(
                ShaderKind::Wesl,
                initial_sway,
                "embedded://etgold_client/q3_foliage_sway.wesl",
            ),
        );

        let mut registry = ShaderReloadRegistry::default();
        registry.register_direct(
            TEST_HANDLE_A,
            "q3_enhanced.wgsl",
            "embedded://etgold_client/q3_enhanced.wesl",
            ShaderKind::Wesl,
            ENHANCED_V1,
        );
        registry.register_composed(
            TEST_HANDLE_B,
            ComposedShaderSpec {
                primary_file_name: "q3_foliage_sway.wgsl",
                dependency_file_name: "q3_enhanced.wgsl",
                embedded_path: "embedded://etgold_client/q3_foliage_sway.wesl",
                kind: ShaderKind::Wesl,
                embedded_primary: FOLIAGE_V1,
                embedded_dependency: ENHANCED_V1,
                compose: crate::render::visual_lab::foliage_sway_shader_source_with_body,
            },
        );
        let watched = registry.watched_file_names();
        assert!(watched.contains("q3_enhanced.wgsl"));
        assert!(watched.contains("q3_foliage_sway.wgsl"));
        let feedback = ShaderReloadFeedback::default();

        // Editing q3_foliage_sway.wgsl updates only foliage sway with spliced structs intact.
        dir.write("q3_foliage_sway.wgsl", &minimal_foliage_body("v2"));
        assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 1);
        let sway_src = shaders.get(&TEST_HANDLE_B).unwrap().source.as_str();
        assert!(sway_src.contains("fn sway_v2()"));
        assert!(sway_src.contains("v1: f32"));

        // Editing q3_enhanced.wgsl updates BOTH q3_enhanced and re-composes q3_foliage_sway.
        dir.write("q3_enhanced.wgsl", &minimal_q3_enhanced("v2"));
        assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 2);
        let sway_src = shaders.get(&TEST_HANDLE_B).unwrap().source.as_str();
        assert!(sway_src.contains("fn sway_v2()"));
        assert!(sway_src.contains("v2: f32"));
        assert!(!sway_src.contains("//#Q3_MATERIAL_STRUCTS"));

        // Removing the required structs keeps the previous valid foliage sway shader intact.
        let sway_before_break = sway_src.to_string();
        dir.write("q3_enhanced.wgsl", "fn broken_without_structs() {}");
        assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 1);
        assert_eq!(
            shaders.get(&TEST_HANDLE_B).unwrap().source.as_str(),
            sway_before_break
        );
    }

    #[test]
    fn hot_reload_rolls_back_on_compile_error_and_advances_on_success() {
        let dir = TestTempDir::new("rollback");
        let v0 = "fn v0() {}";
        dir.write("q3_sky.wgsl", v0);

        let mut shaders = Assets::<Shader>::default();
        let _ = shaders.insert(
            &TEST_HANDLE_A,
            build_shader(ShaderKind::Wesl, v0, "embedded://etgold_client/q3_sky.wesl"),
        );

        let mut registry = ShaderReloadRegistry::default();
        registry.register_direct(
            TEST_HANDLE_A,
            "q3_sky.wgsl",
            "embedded://etgold_client/q3_sky.wesl",
            ShaderKind::Wesl,
            v0,
        );
        let feedback = ShaderReloadFeedback::default();

        // Edit #1 succeeds and advances last_good_source to v1.
        let v1 = "fn v1() {}";
        dir.write("q3_sky.wgsl", v1);
        assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 1);
        feedback.record_succeeded(TEST_HANDLE_A.id());
        assert_eq!(registry.apply_feedback(&mut shaders, &feedback), 0);
        assert_eq!(shaders.get(&TEST_HANDLE_A).unwrap().source.as_str(), v1);

        // Edit #2 fails compilation -> rollback restores v1 (not v0).
        let broken = "fn broken( { !!!";
        dir.write("q3_sky.wgsl", broken);
        assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 1);
        assert_eq!(shaders.get(&TEST_HANDLE_A).unwrap().source.as_str(), broken);
        feedback.record_failed(TEST_HANDLE_A.id());
        assert_eq!(registry.apply_feedback(&mut shaders, &feedback), 1);
        assert_eq!(shaders.get(&TEST_HANDLE_A).unwrap().source.as_str(), v1);

        // Polling the same broken file again does not re-trigger a failure loop.
        assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 0);
        assert_eq!(shaders.get(&TEST_HANDLE_A).unwrap().source.as_str(), v1);

        // Saving a valid fix reloads immediately.
        let v2 = "fn v2() {}";
        dir.write("q3_sky.wgsl", v2);
        assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 1);
        assert_eq!(shaders.get(&TEST_HANDLE_A).unwrap().source.as_str(), v2);
    }

    #[test]
    fn resolve_shader_dir_prefers_override_and_falls_back_to_manifest_dir() {
        let dir = TestTempDir::new("resolve");
        assert_eq!(
            resolve_shader_dir_from(Some(dir.path()), Path::new("/nonexistent")),
            Some(dir.path().to_path_buf())
        );
        assert_eq!(
            resolve_shader_dir_from(Some(&dir.path().join("missing")), Path::new("/nonexistent")),
            None
        );

        let resolved = resolve_shader_dir().expect("workspace assets/shaders exists");
        assert!(resolved.join("q3_sky.wgsl").is_file());
    }
}

//! Fast-iteration loose directory builds (`--loose` / `--watch`) and `.egw` world budget
//! validation reporting (issue #151).
//!
//! Writes compiled `.egw` manifests, `.egwsurf` surfaces, `EHF1` tiles, `.arena` scripts, and
//! `src/` assets directly into a target directory (e.g. an isolated `etmain/`), skipping
//! unchanged files so mappers can iterate in TrenchBroom/Blender without ZIP overhead.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use etgold_bsp::MAX_EGWBIN_BYTES;
use etgold_bsp::{
    EgwManifest, MAX_EGW_BRUSHES, MAX_EGW_INLINE_MODELS, MAX_EGW_INSTANCES, MAX_EGW_MANIFEST_BYTES,
    MAX_EGW_TERRITORIES, MAX_EGW_TILES,
};
use etgold_models::{GlbLimits, GlbScene};
use glam::Vec3;

use crate::manifest::{Manifest, WorldSpec};
use crate::prop_collision::is_collision_node_name;
use crate::world::{BUILTIN_WORLDS, CompiledWorld};
use crate::{Contents, EntrySource, MANIFEST_FILE, ModkitError, io_err};

/// Single `.glb` file size threshold above which [`WorldBudgetReport`] emits a warning (8 MiB).
pub const WARN_GLB_FILE_BYTES: u64 = 8 << 20;
/// Visual AABB extent (id units) above which a `.glb` prop without `col_*` hulls emits a warning.
pub const LARGE_PROP_COLLISION_EXTENT: f32 = 64.0;
/// Default polling interval used by [`watch_packs_loose`].
pub const DEFAULT_WATCH_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Utilization percentage threshold above which a budget warning is emitted.
const BUDGET_WARN_PCT: f64 = 80.0;
/// Maximum file size compared byte-for-byte before falling back to `(len, mtime)` skip checks.
const INLINE_COMPARE_LIMIT_BYTES: u64 = 4 << 20;
/// Maximum `.glb` read into memory during budget/collision inspection (64 MiB).
const MAX_INSPECT_GLB_BYTES: u64 = 64 << 20;

/// Snapshot of regular file sizes and modification timestamps under a pack directory.
pub type PackFingerprint = BTreeMap<PathBuf, (u64, Option<SystemTime>)>;

/// Compiled `.egw` engine budget metrics and quality warnings for a `[world]` pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorldBudgetReport {
    /// Map stem (e.g. `"my_valley"`).
    pub map: String,
    /// Heightfield tile count (`<= MAX_EGW_TILES`).
    pub tiles: usize,
    /// Static prop instance count (`<= MAX_EGW_INSTANCES`).
    pub instances: usize,
    /// Total convex collision brushes across worldspawn, props, and inline models.
    pub collision_brushes: usize,
    /// Inline brush submodels (`*1`, `*2`, ...).
    pub inline_models: usize,
    /// Strategic territory regions.
    pub territories: usize,
    /// Serialized `maps/<map>.egw` manifest size in bytes (`<= MAX_EGW_MANIFEST_BYTES`).
    pub manifest_bytes: usize,
    /// Binary `maps/<map>.egwbin` sidecar size in bytes (`<= MAX_EGWBIN_BYTES`, `0` if absent).
    pub sidecar_bytes: usize,
    /// Number of distinct `.glb` prop models referenced by instances.
    pub unique_glb_models: usize,
    /// Total byte size of packaged `.glb` models.
    pub total_glb_bytes: u64,
    /// Total byte size of packaged texture/image assets (`.tga`, `.png`, `.jpg`, `.ktx2`, `.dds`).
    pub texture_bytes: u64,
    /// Non-fatal warnings (oversized `.glb`s, large props missing `col_*`, high budget usage).
    pub warnings: Vec<String>,
}

impl fmt::Display for WorldBudgetReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pct = |n: usize, cap: usize| -> f64 { (n as f64 / cap as f64) * 100.0 };
        let mib = |bytes: u64| -> f64 { bytes as f64 / (1024.0 * 1024.0) };
        writeln!(f, "World budget for '{}':", self.map)?;
        writeln!(
            f,
            "  Heightfield tiles : {} / {} ({:.1}%)",
            self.tiles,
            MAX_EGW_TILES,
            pct(self.tiles, MAX_EGW_TILES)
        )?;
        writeln!(
            f,
            "  Prop instances    : {} / {} ({:.1}%)",
            self.instances,
            MAX_EGW_INSTANCES,
            pct(self.instances, MAX_EGW_INSTANCES)
        )?;
        writeln!(
            f,
            "  Collision brushes : {} / {} ({:.1}%)",
            self.collision_brushes,
            MAX_EGW_BRUSHES,
            pct(self.collision_brushes, MAX_EGW_BRUSHES)
        )?;
        writeln!(
            f,
            "  Inline models     : {} / {} ({:.1}%)",
            self.inline_models,
            MAX_EGW_INLINE_MODELS,
            pct(self.inline_models, MAX_EGW_INLINE_MODELS)
        )?;
        writeln!(
            f,
            "  Territories       : {} / {} ({:.1}%)",
            self.territories,
            MAX_EGW_TERRITORIES,
            pct(self.territories, MAX_EGW_TERRITORIES)
        )?;
        writeln!(
            f,
            "  Manifest size     : {:.2} MiB / {:.2} MiB ({:.1}%)",
            mib(self.manifest_bytes as u64),
            mib(MAX_EGW_MANIFEST_BYTES as u64),
            pct(self.manifest_bytes, MAX_EGW_MANIFEST_BYTES)
        )?;
        writeln!(
            f,
            "  Binary sidecar    : {:.2} MiB / {:.2} MiB ({:.1}%)",
            mib(self.sidecar_bytes as u64),
            mib(MAX_EGWBIN_BYTES as u64),
            pct(self.sidecar_bytes, MAX_EGWBIN_BYTES)
        )?;
        writeln!(
            f,
            "  Unique .glb models: {} ({:.2} MiB packaged)",
            self.unique_glb_models,
            mib(self.total_glb_bytes)
        )?;
        write!(
            f,
            "  Packaged textures : {:.2} MiB",
            mib(self.texture_bytes)
        )?;
        for warning in &self.warnings {
            write!(f, "\n  WARNING: {warning}")?;
        }
        Ok(())
    }
}

/// Result of [`validate_pack_report`].
#[derive(Debug, Clone)]
pub struct ValidationReport {
    /// Parsed `pack.toml` manifest.
    pub manifest: Manifest,
    /// Compiled `.egw` budget report (`Some` for `[world]` packs, `None` for classic mod packs).
    pub world_budget: Option<WorldBudgetReport>,
}

/// Result of [`build_pack_loose`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LooseBuildReport {
    /// Target loose directory written to.
    pub out_dir: PathBuf,
    /// Relative VFS paths in the build, sorted.
    pub entries: Vec<String>,
    /// Number of files written or updated on disk.
    pub written: usize,
    /// Number of files already identical on disk and skipped.
    pub skipped: usize,
    /// Compiled `.egw` budget report when building a world pack or built-in world.
    pub world_budget: Option<WorldBudgetReport>,
}

/// Validates a pack directory and computes a [`WorldBudgetReport`] for `[world]` packs.
///
/// # Errors
/// Returns [`ModkitError`] on invalid manifest, missing assets, or failed `.egw` compilation.
pub fn validate_pack_report(pack_dir: &Path) -> Result<ValidationReport, ModkitError> {
    let manifest_path = pack_dir.join(MANIFEST_FILE);
    let text = fs::read_to_string(&manifest_path).map_err(io_err(&manifest_path))?;
    let manifest = Manifest::parse(&text, &manifest_path)?;
    if let Some(world) = &manifest.world {
        let contents = crate::world_pack::assemble_world_pack(pack_dir, &manifest, world)?;
        let budget = analyze_world_budget(world, &contents)?;
        return Ok(ValidationReport {
            manifest,
            world_budget: Some(budget),
        });
    }
    let manifest = crate::validate_pack(pack_dir)?;
    Ok(ValidationReport {
        manifest,
        world_budget: None,
    })
}

/// Builds a pack directory (or built-in world directory) into a loose directory layout without
/// ZIP compression, skipping unchanged files.
///
/// # Errors
/// Returns [`ModkitError`] on compilation or filesystem errors.
pub fn build_pack_loose(pack_dir: &Path, out_dir: &Path) -> Result<LooseBuildReport, ModkitError> {
    let (contents, world_budget) = if !pack_dir.join(MANIFEST_FILE).exists()
        && let Some(compiled) = compile_builtin_world_if_matching(pack_dir)
    {
        let compiled = compiled.map_err(ModkitError::Content)?;
        let map_name = compiled.manifest.name.clone();
        let contents = compiled_world_to_contents(compiled)?;
        let budget = analyze_map_budget(&map_name, &contents, &[])?;
        (contents, Some(budget))
    } else {
        let (manifest, contents) = crate::assemble_pack_contents(pack_dir)?;
        let budget = manifest
            .world
            .as_ref()
            .map(|world| analyze_world_budget(world, &contents))
            .transpose()?;
        (contents, budget)
    };

    fs::create_dir_all(out_dir).map_err(io_err(out_dir))?;
    let mut written = 0usize;
    let mut skipped = 0usize;

    // An `.egwbin` sidecar left by an earlier build would be merged into a manifest that no
    // longer ships one.
    if let Some(budget) = &world_budget {
        let sidecar = EgwManifest::sidecar_vfs_path(&budget.map);
        let stale = out_dir.join(&sidecar);
        if !contents.files.contains_key(&sidecar) && stale.is_file() {
            fs::remove_file(&stale).map_err(io_err(&stale))?;
            written += 1;
        }
    }
    let mut entries = Vec::with_capacity(contents.files.len());

    for (rel, source) in &contents.files {
        let dest = out_dir.join(rel);
        if write_loose_entry(&dest, source)? {
            written += 1;
        } else {
            skipped += 1;
        }
        entries.push(rel.clone());
    }

    Ok(LooseBuildReport {
        out_dir: out_dir.to_owned(),
        entries,
        written,
        skipped,
        world_budget,
    })
}

/// Collects a deterministic snapshot of regular file sizes and mtimes under `pack_dir`.
///
/// Hidden entries (leading `.`) and `ignore_dir` (if located inside `pack_dir`) are skipped so
/// writing loose output inside a subdirectory never triggers infinite watch loops.
///
/// # Errors
/// Returns [`ModkitError::Io`] if directory traversal fails.
pub fn collect_pack_fingerprint(
    pack_dir: &Path,
    ignore_dir: Option<&Path>,
) -> Result<PackFingerprint, ModkitError> {
    let mut out = BTreeMap::new();
    let ignore_canon = ignore_dir.and_then(|p| fs::canonicalize(p).ok());
    collect_fingerprint_rec(pack_dir, ignore_dir, ignore_canon.as_deref(), &mut out)?;
    Ok(out)
}

fn collect_fingerprint_rec(
    dir: &Path,
    ignore_raw: Option<&Path>,
    ignore_canon: Option<&Path>,
    out: &mut PackFingerprint,
) -> Result<(), ModkitError> {
    if let Some(ign) = ignore_raw
        && dir == ign
    {
        return Ok(());
    }
    if let Some(ign_c) = ignore_canon
        && let Ok(cur_c) = fs::canonicalize(dir)
        && cur_c == ign_c
    {
        return Ok(());
    }
    for entry in fs::read_dir(dir).map_err(io_err(dir))? {
        let entry = entry.map_err(io_err(dir))?;
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        let file_type = entry.file_type().map_err(io_err(&path))?;
        if file_type.is_dir() {
            collect_fingerprint_rec(&path, ignore_raw, ignore_canon, out)?;
        } else if file_type.is_file() {
            let meta = entry.metadata().map_err(io_err(&path))?;
            out.insert(path, (meta.len(), meta.modified().ok()));
        }
    }
    Ok(())
}

/// Performs an initial loose build for all `packs`, then polls for source file changes and
/// incrementally rebuilds modified packs into `out_dir`.
///
/// # Errors
/// Returns [`ModkitError`] if the initial build or initial directory scan fails. Subsequent watch
/// rebuild errors are logged so the mapper can fix syntax errors and save again.
pub fn watch_packs_loose(
    packs: &[PathBuf],
    out_dir: &Path,
    poll_interval: Duration,
) -> Result<(), ModkitError> {
    let mut fingerprints = Vec::with_capacity(packs.len());
    for pack in packs {
        let report = build_pack_loose(pack, out_dir)?;
        tracing::info!(
            pack = %pack.display(),
            out = %report.out_dir.display(),
            written = report.written,
            skipped = report.skipped,
            "initial loose build complete"
        );
        if let Some(budget) = &report.world_budget {
            tracing::info!("\n{budget}");
        }
        let fp = collect_pack_fingerprint(pack, Some(out_dir))?;
        fingerprints.push(fp);
    }

    tracing::info!(
        interval_ms = poll_interval.as_millis() as u64,
        "watching pack directories for changes (Ctrl-C to stop)"
    );
    loop {
        std::thread::sleep(poll_interval);
        for (pack, prev_fp) in packs.iter().zip(&mut fingerprints) {
            let Ok(next_fp) = collect_pack_fingerprint(pack, Some(out_dir)) else {
                continue;
            };
            if next_fp == *prev_fp {
                continue;
            }
            *prev_fp = next_fp;
            match build_pack_loose(pack, out_dir) {
                Ok(report) => {
                    tracing::info!(
                        pack = %pack.display(),
                        written = report.written,
                        skipped = report.skipped,
                        "rebuilt loose world"
                    );
                    if let Some(budget) = &report.world_budget {
                        tracing::info!("\n{budget}");
                    }
                }
                Err(err) => {
                    tracing::error!(pack = %pack.display(), "{err}");
                }
            }
        }
    }
}

/// Computes engine budget counts and quality warnings from assembled `[world]` pack contents.
pub(crate) fn analyze_world_budget(
    world: &WorldSpec,
    contents: &Contents,
) -> Result<WorldBudgetReport, ModkitError> {
    analyze_map_budget(&world.map, contents, &world.allow_missing_collision)
}

fn analyze_map_budget(
    map_name: &str,
    contents: &Contents,
    allow_missing_collision: &[String],
) -> Result<WorldBudgetReport, ModkitError> {
    let egw_path = format!("maps/{map_name}.egw");
    let egw_source = contents.files.get(&egw_path).ok_or_else(|| {
        ModkitError::Content(format!("assembled world pack is missing '{egw_path}'"))
    })?;
    let egw_bytes = read_entry_bytes(egw_source, MAX_INSPECT_GLB_BYTES)?;
    let manifest_bytes = egw_bytes.len();
    let egw_text = std::str::from_utf8(&egw_bytes)
        .map_err(|e| ModkitError::Content(format!("'{egw_path}' is not valid UTF-8: {e}")))?;
    let sidecar_path = EgwManifest::sidecar_vfs_path(map_name);
    let sidecar = match contents.files.get(&sidecar_path) {
        Some(source) => Some(read_entry_bytes(source, MAX_EGWBIN_BYTES as u64)?),
        None => None,
    };
    let sidecar_bytes = sidecar.as_ref().map_or(0, Vec::len);
    let manifest = EgwManifest::parse_with_sidecar(egw_text, sidecar.as_deref())
        .map_err(|e| ModkitError::Content(format!("invalid '{egw_path}' (+ sidecar): {e}")))?;

    let mut total_glb_bytes = 0u64;
    let mut texture_bytes = 0u64;
    let mut entries_by_lower: BTreeMap<String, (&str, &EntrySource)> = BTreeMap::new();
    for (path, source) in &contents.files {
        let len = entry_byte_len(source)?;
        let lower = path.to_ascii_lowercase();
        if lower.ends_with(".glb") {
            total_glb_bytes = total_glb_bytes.saturating_add(len);
        } else if is_texture_ext(&lower) {
            texture_bytes = texture_bytes.saturating_add(len);
        }
        entries_by_lower.insert(lower, (path.as_str(), source));
    }

    let mut referenced_glbs = BTreeSet::new();
    for inst in &manifest.instances {
        if inst.model_path.to_ascii_lowercase().ends_with(".glb") {
            referenced_glbs.insert(inst.model_path.to_ascii_lowercase());
        }
    }

    let mut warnings = Vec::new();
    let inline_brushes: usize = manifest.inline_models.iter().map(|m| m.brushes.len()).sum();
    let collision_brushes = manifest.collision_brushes.len() + inline_brushes;

    check_budget_warn(
        &mut warnings,
        "heightfield tiles",
        manifest.tiles.len(),
        MAX_EGW_TILES,
    );
    check_budget_warn(
        &mut warnings,
        "prop instances",
        manifest.instances.len(),
        MAX_EGW_INSTANCES,
    );
    check_budget_warn(
        &mut warnings,
        "collision brushes",
        collision_brushes,
        MAX_EGW_BRUSHES,
    );
    check_budget_warn(
        &mut warnings,
        "inline models",
        manifest.inline_models.len(),
        MAX_EGW_INLINE_MODELS,
    );
    check_budget_warn(
        &mut warnings,
        "territories",
        manifest.territories.len(),
        MAX_EGW_TERRITORIES,
    );
    check_budget_warn(
        &mut warnings,
        "manifest bytes",
        manifest_bytes,
        MAX_EGW_MANIFEST_BYTES,
    );
    check_budget_warn(
        &mut warnings,
        "binary sidecar bytes",
        sidecar_bytes,
        MAX_EGWBIN_BYTES,
    );

    let allow_missing_collision: BTreeSet<_> = allow_missing_collision
        .iter()
        .map(|path| path.to_ascii_lowercase())
        .collect();
    let runtime_limits = GlbLimits::runtime_prop();
    for lower_glb in &referenced_glbs {
        let Some(&(display_path, source)) = entries_by_lower.get(lower_glb) else {
            continue;
        };
        let len = entry_byte_len(source)?;
        if len > WARN_GLB_FILE_BYTES {
            warnings.push(format!(
                "oversized prop '{display_path}' ({:.2} MiB > {:.2} MiB recommendation)",
                len as f64 / (1024.0 * 1024.0),
                WARN_GLB_FILE_BYTES as f64 / (1024.0 * 1024.0),
            ));
        }
        if len > MAX_INSPECT_GLB_BYTES {
            continue;
        }
        let Ok(bytes) = read_entry_bytes(source, MAX_INSPECT_GLB_BYTES) else {
            continue;
        };
        match GlbScene::from_bytes(&bytes, &GlbLimits::default()) {
            Ok(mut scene) => {
                let total_verts: usize = scene.primitives.iter().map(|p| p.positions.len()).sum();
                let total_idxs: usize = scene.primitives.iter().map(|p| p.indices.len()).sum();
                if total_verts > runtime_limits.max_vertices
                    || total_idxs > runtime_limits.max_indices
                {
                    warnings.push(format!(
                        "prop '{display_path}' exceeds runtime_prop mesh caps \
                         ({total_verts} verts / {total_idxs} indices)"
                    ));
                }
                scene.convert_to_id_tech_axes();
                let mut has_col = false;
                let mut vis_lo = Vec3::splat(f32::INFINITY);
                let mut vis_hi = Vec3::splat(f32::NEG_INFINITY);
                for prim in &scene.primitives {
                    if prim
                        .node_name
                        .as_deref()
                        .is_some_and(is_collision_node_name)
                    {
                        has_col = true;
                        continue;
                    }
                    for &pos in &prim.positions {
                        if pos.is_finite() {
                            vis_lo = vis_lo.min(pos);
                            vis_hi = vis_hi.max(pos);
                        }
                    }
                }
                if !has_col && vis_lo.is_finite() && vis_hi.is_finite() {
                    let max_extent = (vis_hi - vis_lo).max_element();
                    if max_extent >= LARGE_PROP_COLLISION_EXTENT
                        && !allow_missing_collision.contains(lower_glb)
                    {
                        warnings.push(format!(
                            "large prop '{display_path}' (extent {max_extent:.1} u) has no col_* \
                             collision hulls"
                        ));
                    }
                }
            }
            Err(err) => {
                warnings.push(format!("cannot inspect '{display_path}': {err}"));
            }
        }
    }

    Ok(WorldBudgetReport {
        map: manifest.name,
        tiles: manifest.tiles.len(),
        instances: manifest.instances.len(),
        collision_brushes,
        inline_models: manifest.inline_models.len(),
        territories: manifest.territories.len(),
        manifest_bytes,
        sidecar_bytes,
        unique_glb_models: referenced_glbs.len(),
        total_glb_bytes,
        texture_bytes,
        warnings,
    })
}

fn check_budget_warn(warnings: &mut Vec<String>, label: &str, used: usize, cap: usize) {
    let pct = (used as f64 / cap as f64) * 100.0;
    if pct >= BUDGET_WARN_PCT {
        warnings.push(format!(
            "{label} at {used}/{cap} ({pct:.1}%, over {BUDGET_WARN_PCT:.0}% budget)"
        ));
    }
}

fn is_texture_ext(lower_path: &str) -> bool {
    [".tga", ".png", ".jpg", ".jpeg", ".ktx2", ".dds"]
        .iter()
        .any(|ext| lower_path.ends_with(ext))
}

fn entry_byte_len(source: &EntrySource) -> Result<u64, ModkitError> {
    match source {
        EntrySource::Bytes(bytes) => Ok(bytes.len() as u64),
        EntrySource::File(path) => Ok(fs::metadata(path).map_err(io_err(path))?.len()),
    }
}

fn read_entry_bytes(source: &EntrySource, max_bytes: u64) -> Result<Vec<u8>, ModkitError> {
    match source {
        EntrySource::Bytes(bytes) => Ok(bytes.clone()),
        EntrySource::File(path) => crate::terrain_import::read_bounded_file(path, max_bytes),
    }
}

/// Writes one entry to `dest`, returning `true` if the file was written or updated and `false`
/// if an identical file already existed at `dest`.
fn write_loose_entry(dest: &Path, source: &EntrySource) -> Result<bool, ModkitError> {
    match source {
        EntrySource::Bytes(bytes) => {
            if let Ok(meta) = fs::metadata(dest)
                && meta.is_file()
                && meta.len() == bytes.len() as u64
                && fs::read(dest).is_ok_and(|existing| existing == *bytes)
            {
                return Ok(false);
            }
            if let Some(parent) = dest.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent).map_err(io_err(parent))?;
            }
            fs::write(dest, bytes).map_err(io_err(dest))?;
            Ok(true)
        }
        EntrySource::File(src_path) => {
            let src_meta = fs::metadata(src_path).map_err(io_err(src_path))?;
            if let Ok(dest_meta) = fs::metadata(dest)
                && dest_meta.is_file()
                && dest_meta.len() == src_meta.len()
            {
                let same = if src_meta.len() <= INLINE_COMPARE_LIMIT_BYTES {
                    matches!(
                        (fs::read(src_path), fs::read(dest)),
                        (Ok(a), Ok(b)) if a == b
                    )
                } else {
                    matches!(
                        (src_meta.modified(), dest_meta.modified()),
                        (Ok(src_t), Ok(dest_t)) if dest_t >= src_t
                    )
                };
                if same {
                    return Ok(false);
                }
            }
            if let Some(parent) = dest.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent).map_err(io_err(parent))?;
            }
            fs::copy(src_path, dest).map_err(io_err(dest))?;
            Ok(true)
        }
    }
}

fn compile_builtin_world_if_matching(pack_dir: &Path) -> Option<Result<CompiledWorld, String>> {
    let name = pack_dir.file_name()?.to_str()?;
    if !BUILTIN_WORLDS.contains(&name) {
        return None;
    }
    let compiled = match name {
        "ironvalley" => crate::showcase::compile_iron_valley(),
        _ => return None,
    };
    Some(compiled.and_then(|mut world| {
        world.bake_navmesh()?;
        Ok(world)
    }))
}

fn compiled_world_to_contents(compiled: CompiledWorld) -> Result<Contents, ModkitError> {
    let mut contents = Contents::default();
    for (path, bytes) in compiled.manifest_files().map_err(ModkitError::Content)? {
        contents.add(path, bytes, "compiled .egw manifest")?;
    }
    for (path, bytes) in compiled.heightfield_files {
        contents.add(path, bytes, "compiled heightfield tile")?;
    }
    for (path, bytes) in compiled.extra_files {
        contents.add(path, bytes, "compiled world companion")?;
    }
    Ok(contents)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glb::{GeoAccum, GlbBuilder};
    use crate::init_world;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("etgold-loose-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("scratch dir");
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn large_uncollided_glb() -> Vec<u8> {
        let mut b = GlbBuilder::new();
        let mat = b.add_material("stone", [0.5, 0.5, 0.5, 1.0], 0.0, 0.9);
        let mut geo = GeoAccum::default();
        geo.push_box(Vec3::new(-96.0, -96.0, 0.0), Vec3::new(96.0, 96.0, 192.0));
        let mesh = b.add_mesh("bunker", &geo, mat).expect("mesh");
        let n0 = b.add_node("bunker", Some(mesh), Vec3::ZERO, Vec::new());
        b.finish(vec![n0]).expect("glb")
    }

    #[test]
    fn loose_build_skips_unchanged_files_and_fingerprint_detects_edits() {
        let scratch = Scratch::new("incremental");
        let pack_dir = scratch.0.join("quick_test");
        let out_dir = scratch.0.join("etmain");

        init_world(&pack_dir, false).expect("init_world");
        let first = build_pack_loose(&pack_dir, &out_dir).expect("first loose build");
        assert!(first.written > 0);
        assert_eq!(first.skipped, 0);
        assert!(first.world_budget.is_some());

        let second = build_pack_loose(&pack_dir, &out_dir).expect("second loose build");
        assert_eq!(second.written, 0);
        assert_eq!(second.skipped, first.entries.len());

        let fp_before = collect_pack_fingerprint(&pack_dir, Some(&out_dir)).expect("fp before");
        fs::write(pack_dir.join("CREDITS.md"), b"# Updated Credits\n").expect("edit credits");
        let fp_after = collect_pack_fingerprint(&pack_dir, Some(&out_dir)).expect("fp after");
        assert_ne!(fp_before, fp_after);

        let third = build_pack_loose(&pack_dir, &out_dir).expect("third loose build");
        assert_eq!(third.written, 1);
        assert_eq!(third.skipped, first.entries.len() - 1);
    }

    #[test]
    fn missing_collision_exceptions_match_only_the_listed_vfs_path() {
        let scratch = Scratch::new("decorative");
        let pack_dir = scratch.0.join("garden");
        init_world(&pack_dir, false).expect("init_world");
        for dir in ["props", "foliage"] {
            let models = pack_dir.join("src/models").join(dir);
            fs::create_dir_all(&models).expect("model directory");
            fs::write(models.join("screen.glb"), large_uncollided_glb()).expect("write screen");
        }
        let manifest = pack_dir.join("pack.toml");
        let starter = fs::read_to_string(&manifest).expect("read toml");
        let mut toml = starter.replacen(
            "[world]",
            "[world]\nallow_missing_collision = [\"Models/Foliage/SCREEN.GLB\"]",
            1,
        );
        toml.push_str(
            r#"
[[world.instances]]
model = "models/foliage/screen.glb"
origin = [-256.0, 0.0, 0.0]

[[world.instances]]
model = "models/props/screen.glb"
origin = [256.0, 0.0, 0.0]
"#,
        );
        fs::write(&manifest, &toml).expect("write toml");

        let report = validate_pack_report(&pack_dir).expect("validate");
        let budget = report.world_budget.expect("budget");
        assert_eq!(budget.unique_glb_models, 3);
        assert_eq!(budget.warnings.len(), 1, "{:?}", budget.warnings);
        assert!(budget.warnings[0].contains("models/props/screen.glb"));
        assert!(budget.warnings[0].contains("col_*"));

        let loose = build_pack_loose(&pack_dir, &scratch.0.join("etmain")).expect("loose build");
        assert_eq!(loose.world_budget, Some(budget));

        fs::write(&manifest, toml.replace("SCREEN.GLB", "absent.glb")).expect("edit toml");
        let err = validate_pack_report(&pack_dir).expect_err("missing decorative model");
        assert!(err.to_string().contains("absent.glb"), "{err}");
    }

    #[test]
    fn validate_pack_report_computes_budgets_warns_missing_col_and_rejects_broken_refs() {
        let scratch = Scratch::new("budget");
        let pack_dir = scratch.0.join("budget_valley");

        init_world(&pack_dir, false).expect("init_world");
        let report = validate_pack_report(&pack_dir).expect("valid starter report");
        let budget = report.world_budget.as_ref().expect("world budget");
        assert_eq!(budget.map, "budget_valley");
        assert_eq!(budget.tiles, 1);
        assert_eq!(budget.instances, 1);
        assert_eq!(budget.collision_brushes, 2);
        assert_eq!(budget.unique_glb_models, 1);
        assert!(budget.manifest_bytes > 0);
        assert!(budget.warnings.is_empty(), "{:?}", budget.warnings);
        let formatted = budget.to_string();
        assert!(formatted.contains("Heightfield tiles : 1 / 256"));
        assert!(formatted.contains("Prop instances    : 1 / 32768"));

        // Add a large prop without col_* nodes -> emits missing-collision warning.
        fs::write(
            pack_dir.join("src/models/props/hollow_bunker.glb"),
            large_uncollided_glb(),
        )
        .expect("write bunker");
        let mut toml = fs::read_to_string(pack_dir.join("pack.toml")).expect("read toml");
        toml.push_str(
            "\n[[world.instances]]\n\
             model = \"models/props/hollow_bunker.glb\"\n\
             origin = [-256.0, 0.0, 0.0]\n",
        );
        fs::write(pack_dir.join("pack.toml"), &toml).expect("write toml");

        let warned = validate_pack_report(&pack_dir).expect("valid with warning");
        let wb = warned.world_budget.as_ref().expect("budget");
        assert_eq!(wb.instances, 2);
        assert_eq!(wb.unique_glb_models, 2);
        assert!(
            wb.warnings
                .iter()
                .any(|w| w.contains("hollow_bunker.glb") && w.contains("col_*")),
            "expected missing col_* warning, got {:?}",
            wb.warnings
        );

        // Broken asset reference fails validation.
        toml.push_str(
            "\n[[world.instances]]\n\
             model = \"models/props/missing.glb\"\n\
             origin = [0.0, 0.0, 0.0]\n",
        );
        fs::write(pack_dir.join("pack.toml"), &toml).expect("write broken toml");
        let err = validate_pack_report(&pack_dir).expect_err("broken ref must fail");
        assert!(err.to_string().contains("missing.glb"), "{err}");
    }
}

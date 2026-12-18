//! `etgold-modkit` builds world and mod packs (`pack.toml` + `src/`) into `.pk3` archives.
//!
//! * every `[[model]]` GLB is converted to a static MD3 (see [`convert`]) with one TGA/JPG
//!   texture and one shader per surface; the shaders go to `scripts/<pack name>.shader`;
//! * every other file under `src/` is copied verbatim to the same relative path (GLB/glTF and
//!   Blender sources are skipped); a `CREDITS.md` next to `pack.toml` is added at the root;
//! * the pk3 is a deterministic deflate ZIP (sorted entries, fixed timestamps), so unchanged
//!   sources give a byte-identical pk3.
//!
//! See `mods/README.md` for the manifest reference.

pub mod bounds;
pub mod command_map;
pub mod convert;
pub mod cutout;
pub(crate) mod glb;
pub mod init_world;
pub mod loose;
pub mod manifest;
pub mod navmesh;
pub mod noise;
pub mod omnibot_import;
pub mod pbr;
pub mod probes;
pub mod prop_collision;
pub mod scatter;
pub mod showcase;
pub mod skybox_3d;
pub mod terrain_import;
pub mod texture;
pub mod trenchbroom;
pub mod vehicles;
pub mod water;
pub mod world;
pub mod world_pack;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use etgold_models::{GlbLimits, GlbScene, Md3Limits};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipWriter};

pub use bounds::{
    PERIMETER_CLIP_CONTENTS, PERIMETER_CLIP_SURFACE_FLAGS, ResolvedWorldBounds,
    WORLDSPAWN_BOUNDS_MAXS_KEY, WORLDSPAWN_BOUNDS_MINS_KEY, WORLDSPAWN_BOUNDS_MODE_KEY,
    WORLDSPAWN_BOUNDS_RETURN_SECS_KEY, apply_world_bounds, build_perimeter_clip_brushes,
    inject_worldspawn_bounds_keys, resolve_world_bounds,
};
pub use cutout::{HeightfieldCutoutMask, triangulate_tile_with_cutout};
pub use init_world::{InitWorldReport, init_world};
pub use loose::{
    LooseBuildReport, ValidationReport, WorldBudgetReport, build_pack_loose, validate_pack_report,
    watch_packs_loose,
};
pub use manifest::{
    MAX_WORLD_VEHICLES, Manifest, WorldBoundsConfig, WorldBoundsMode, WorldSpec, WorldVehicleSpec,
};
pub use navmesh::{NavBakeConfig, NavBakeReport, bake_nav_for_pack, bake_navmesh};
pub use omnibot_import::{OmniBotImportReport, convert_omnibot_to_bot_toml, import_omnibot_files};
pub use probes::{
    ProbeBakeConfig, ProbeGrid, bake_probe_grid, extract_portal_areas_and_prefabs,
    sample_probe_grid,
};
pub use skybox_3d::{
    DEFAULT_SKYBOX_3D_CLIP_FAR, DEFAULT_SKYBOX_3D_CLIP_NEAR, DEFAULT_SKYBOX_3D_SCALE, EgwSkybox3d,
    EgwSkybox3dFog, MAX_SKYBOX_3D_SCALE, MIN_SKYBOX_3D_SCALE, PackagedSkybox3dAsset,
    SkyCameraEntity, WorldSkybox3dConfig, extract_sky_camera_entity, merge_skybox_3d_with_entity,
    validate_skybox_3d, validate_vista_glb_package,
};
pub use water::{
    CompiledWaterOutput, CompiledWaterVolume, WorldWaterConfig, compile_water_volumes,
    inject_worldspawn_waterfogvars,
};
pub use world_pack::build_terrain_preview_for_pack;

/// Manifest file name inside a pack directory.
pub const MANIFEST_FILE: &str = "pack.toml";
/// Source directory inside a pack directory.
pub const SOURCE_DIR: &str = "src";
/// Extensions of authoring sources that are never copied into the pk3.
const SOURCE_ONLY_EXTENSIONS: &[&str] = &["glb", "gltf", "blend", "blend1"];
/// Upper bound on a single copied file (a mod pack is not a map pack).
const MAX_COPIED_FILE_BYTES: u64 = 256 << 20;
/// Output buffer size for streaming `.pk3` writes (256 KiB).
const PK3_WRITE_BUF_BYTES: usize = 256 * 1024;

/// Errors from [`build_pack`].
#[derive(Debug, thiserror::Error)]
pub enum ModkitError {
    /// Filesystem error.
    #[error("{path}: {source}")]
    Io {
        /// Path involved.
        path: PathBuf,
        /// Underlying error.
        source: std::io::Error,
    },
    /// Invalid `pack.toml`.
    #[error("{path}: {message}")]
    Manifest {
        /// Manifest path.
        path: PathBuf,
        /// What is wrong.
        message: String,
    },
    /// A model could not be converted.
    #[error("model {src} -> {out}: {message}")]
    Model {
        /// GLB source.
        src: PathBuf,
        /// MD3 output path.
        out: String,
        /// What went wrong.
        message: String,
    },
    /// Two files map to the same pk3 path, or a path is unusable.
    #[error("{0}")]
    Content(String),
    /// Writing the ZIP failed.
    #[error("writing {path}: {message}")]
    Zip {
        /// Output path.
        path: PathBuf,
        /// What went wrong.
        message: String,
    },
}

pub(crate) fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> ModkitError + '_ {
    move |source| ModkitError::Io {
        path: path.to_owned(),
        source,
    }
}

/// Result of a successful [`build_pack`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildReport {
    /// Written pk3.
    pub pk3: PathBuf,
    /// pk3 entry names, sorted.
    pub entries: Vec<String>,
}

/// Source of one `.pk3` entry: generated in memory or streamed directly from disk.
pub(crate) enum EntrySource {
    Bytes(Vec<u8>),
    File(PathBuf),
}

impl EntrySource {
    fn read_bytes(&self, disk_limit: Option<u64>) -> Result<Cow<'_, [u8]>, ModkitError> {
        match self {
            Self::Bytes(bytes) => Ok(Cow::Borrowed(bytes)),
            Self::File(path) => match disk_limit {
                Some(limit) => terrain_import::read_bounded_file(path, limit),
                None => fs::read(path).map_err(io_err(path)),
            }
            .map(Cow::Owned),
        }
    }
}

/// pk3 contents keyed by entry path, with case-insensitive collision detection (the W:ET
/// filesystem looks pk3 entries up case-insensitively).
#[derive(Default)]
pub(crate) struct Contents {
    pub(crate) files: BTreeMap<String, EntrySource>,
    lower: BTreeMap<String, String>,
}

impl Contents {
    fn add_entry(
        &mut self,
        path: String,
        source: EntrySource,
        origin: &str,
    ) -> Result<(), ModkitError> {
        manifest::check_pk3_path(&path).map_err(ModkitError::Content)?;
        if let Some(existing) = self.lower.insert(path.to_ascii_lowercase(), path.clone()) {
            return Err(ModkitError::Content(format!(
                "{origin} writes '{path}', which is already provided as '{existing}' \
                 (pk3 paths are case-insensitive)"
            )));
        }
        if path.len() >= etgold_models::MAX_QPATH {
            tracing::warn!(path, "pk3 path is 64+ bytes; the game cannot reference it");
        }
        self.files.insert(path, source);
        Ok(())
    }

    pub(crate) fn add(
        &mut self,
        path: String,
        bytes: Vec<u8>,
        origin: &str,
    ) -> Result<(), ModkitError> {
        self.add_entry(path, EntrySource::Bytes(bytes), origin)
    }

    pub(crate) fn add_file(
        &mut self,
        path: String,
        src: PathBuf,
        origin: &str,
    ) -> Result<(), ModkitError> {
        self.add_entry(path, EntrySource::File(src), origin)
    }

    pub(crate) fn contains_ci(&self, path: &str) -> bool {
        self.lower.contains_key(&path.to_ascii_lowercase())
    }

    fn entry_ci(&self, path: &str) -> Option<(&str, &EntrySource)> {
        let original = self.lower.get(&path.to_ascii_lowercase())?;
        Some((original, self.files.get(original)?))
    }

    /// [`Self::add`] for generated textures: several `[[model]]` entries reusing one source and
    /// `shader_prefix` (one prop standing in for several stock models) produce byte-identical
    /// textures, which are stored once. A differing file at the same path still fails.
    fn add_shared(
        &mut self,
        path: String,
        bytes: Vec<u8>,
        origin: &str,
    ) -> Result<(), ModkitError> {
        if let Some(EntrySource::Bytes(existing)) = self.files.get(&path)
            && *existing == bytes
        {
            return Ok(());
        }
        self.add(path, bytes, origin)
    }
}

/// Converts every `[[model]]` entry in `manifest` to MD3 + textures + generated shader script.
pub(crate) fn compile_manifest_models(
    pack_dir: &Path,
    manifest: &Manifest,
    contents: &mut Contents,
) -> Result<(), ModkitError> {
    if manifest.model.is_empty() {
        return Ok(());
    }
    let pack = &manifest.pack;
    let mut shader_script = format!(
        "// Generated by etgold-modkit for {} v{}; do not edit.\n",
        pack.name, pack.version
    );
    let limits = Md3Limits::ET_260B;
    let mut emitted_shaders = std::collections::BTreeSet::new();
    for entry in &manifest.model {
        let src_path = pack_dir.join(&entry.src);
        let model_err = |message: String| ModkitError::Model {
            src: entry.src.clone(),
            out: entry.out.clone(),
            message,
        };
        let bytes = fs::read(&src_path).map_err(io_err(&src_path))?;
        let scene = GlbScene::from_bytes(&bytes, &GlbLimits::default())
            .map_err(|e| model_err(e.to_string()))?;
        let converted = convert::convert(scene, entry, &limits).map_err(model_err)?;
        tracing::info!(out = entry.out, "{}", converted.summary);
        let origin = format!("model {}", entry.src.display());
        contents.add(entry.out.clone(), converted.md3, &origin)?;
        for (path, bytes) in converted.textures {
            contents.add_shared(path, bytes, &origin)?;
        }
        for shader in converted.shaders {
            // A reused source + `shader_prefix` yields the same shader again: emit it once.
            if emitted_shaders.insert(shader.clone()) {
                shader_script.push('\n');
                shader_script.push_str(&shader);
            }
        }
    }
    contents.add(
        format!("scripts/{}.shader", pack.name),
        shader_script.into_bytes(),
        "generated shaders",
    )
}

/// Validates a pack directory (`pack.toml` and referenced assets) without writing a `.pk3`.
///
/// For `[world]` packs this validates the manifest, local asset references, `.map` / `.ehf`
/// sources, `col_*` proxies, and compiled `.egw` limits.
///
/// # Errors
/// [`ModkitError`] describing the first problem found.
pub fn validate_pack(pack_dir: &Path) -> Result<Manifest, ModkitError> {
    let manifest_path = pack_dir.join(MANIFEST_FILE);
    let text = fs::read_to_string(&manifest_path).map_err(io_err(&manifest_path))?;
    let manifest = Manifest::parse(&text, &manifest_path)?;
    if let Some(world) = &manifest.world {
        world_pack::assemble_world_pack(pack_dir, &manifest, world)?;
        return Ok(manifest);
    }

    let mut contents = Contents::default();
    for entry in &manifest.model {
        let src_path = pack_dir.join(&entry.src);
        let meta = fs::metadata(&src_path).map_err(io_err(&src_path))?;
        if !meta.is_file() {
            return Err(ModkitError::Content(format!(
                "model source '{}' is not a regular file",
                src_path.display()
            )));
        }
        let origin = format!("model {}", entry.src.display());
        contents.add(entry.out.clone(), Vec::new(), &origin)?;
    }
    if !manifest.model.is_empty() {
        contents.add(
            format!("scripts/{}.shader", manifest.pack.name),
            Vec::new(),
            "generated shaders",
        )?;
    }
    collect_classic_src(pack_dir, &manifest, &mut contents)?;
    if contents.files.is_empty() {
        return Err(ModkitError::Content(format!(
            "pack '{}' has no content (no [[model]] entries and no files under src/)",
            manifest.pack.name
        )));
    }
    Ok(manifest)
}

fn collect_classic_src(
    pack_dir: &Path,
    manifest: &Manifest,
    contents: &mut Contents,
) -> Result<(), ModkitError> {
    let src_root = pack_dir.join(SOURCE_DIR);
    if src_root.is_dir() {
        let mut files = Vec::new();
        collect_files(&src_root, &mut files)?;
        files.sort();
        for path in files {
            let rel = path
                .strip_prefix(&src_root)
                .map_err(|_| ModkitError::Content(format!("{} escapes src/", path.display())))?;
            let rel_str = rel
                .components()
                .map(|c| c.as_os_str().to_str())
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| {
                    ModkitError::Content(format!("{} is not a UTF-8 path", path.display()))
                })?
                .join("/");
            let ext = rel
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase);
            if ext
                .as_deref()
                .is_some_and(|e| SOURCE_ONLY_EXTENSIONS.contains(&e))
            {
                if !manifest.model.iter().any(|m| pack_dir.join(&m.src) == path) {
                    tracing::warn!(file = rel_str, "authoring source not used by any [[model]]");
                }
                continue;
            }
            if ext.as_deref() == Some("png") {
                tracing::warn!(
                    file = rel_str,
                    "W:ET 2.60b cannot load PNG textures; use TGA or JPG"
                );
            }
            let origin = path.display().to_string();
            contents.add_file(rel_str, path, &origin)?;
        }
    }
    let credits = pack_dir.join("CREDITS.md");
    if credits.is_file() {
        contents.add_file("CREDITS.md".to_owned(), credits, "pack CREDITS.md")?;
    }
    Ok(())
}

/// Parses `pack.toml` and assembles all `.pk3` / loose entries for `pack_dir`.
pub(crate) fn assemble_pack_contents(pack_dir: &Path) -> Result<(Manifest, Contents), ModkitError> {
    let manifest_path = pack_dir.join(MANIFEST_FILE);
    let text = fs::read_to_string(&manifest_path).map_err(io_err(&manifest_path))?;
    let manifest = Manifest::parse(&text, &manifest_path)?;
    let pack = &manifest.pack;
    let contents = if let Some(world) = &manifest.world {
        tracing::info!(
            pack = pack.name,
            version = pack.version,
            map = world.map,
            "building world pack"
        );
        world_pack::assemble_world_pack(pack_dir, &manifest, world)?
    } else {
        tracing::info!(
            pack = pack.name,
            version = pack.version,
            "building mod pack"
        );
        let mut contents = Contents::default();
        compile_manifest_models(pack_dir, &manifest, &mut contents)?;
        collect_classic_src(pack_dir, &manifest, &mut contents)?;
        if contents.files.is_empty() {
            return Err(ModkitError::Content(format!(
                "pack '{}' has no content (no [[model]] entries and no files under src/)",
                pack.name
            )));
        }
        contents
    };
    Ok((manifest, contents))
}

/// Builds a world as `<name>.pk3` or a classic mod as `<name>_v<version>.pk3` in `out_dir`.
///
/// When `pack.toml` defines a `[world]` table, compiles the ETGold World (`.egw`) pipeline and
/// keeps runtime `.glb` props under `src/`. Otherwise builds a classic `[[model]]` mod pack.
///
/// # Errors
/// [`ModkitError`] describing the first problem; nothing is written on error.
pub fn build_pack(pack_dir: &Path, out_dir: &Path) -> Result<BuildReport, ModkitError> {
    let (manifest, contents) = assemble_pack_contents(pack_dir)?;
    let pack = &manifest.pack;
    let filename = if let Some(world) = &manifest.world {
        if let Ok(budget) = loose::analyze_world_budget(world, &contents) {
            tracing::info!("\n{budget}");
        }
        format!("{}.pk3", pack.name)
    } else {
        // Classic clients cache downloads by filename.
        format!("{}_v{}.pk3", pack.name, pack.version)
    };

    fs::create_dir_all(out_dir).map_err(io_err(out_dir))?;
    let pk3 = out_dir.join(filename);
    write_pk3(&pk3, &contents.files)?;
    tracing::info!(path = %pk3.display(), files = contents.files.len(), "wrote pk3");
    Ok(BuildReport {
        pk3,
        entries: contents.files.into_keys().collect(),
    })
}

/// Regular files under `dir`, recursively, skipping hidden entries and symlinks.
pub(crate) fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), ModkitError> {
    for entry in fs::read_dir(dir).map_err(io_err(dir))? {
        let entry = entry.map_err(io_err(dir))?;
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let file_type = entry.file_type().map_err(io_err(&path))?;
        if file_type.is_dir() {
            collect_files(&path, out)?;
        } else if file_type.is_file() {
            let len = entry.metadata().map_err(io_err(&path))?.len();
            if len > MAX_COPIED_FILE_BYTES {
                return Err(ModkitError::Content(format!(
                    "{} is {len} bytes, over the {MAX_COPIED_FILE_BYTES}-byte limit",
                    path.display()
                )));
            }
            out.push(path);
        } else {
            tracing::warn!(path = %path.display(), "skipping non-regular file");
        }
    }
    Ok(())
}

/// Writes a deterministic deflate ZIP (via a temporary file, renamed into place), streaming
/// disk-backed entries directly through a 256 KiB buffered writer.
fn write_pk3(path: &Path, files: &BTreeMap<String, EntrySource>) -> Result<(), ModkitError> {
    let zip_err = |e: zip::result::ZipError| ModkitError::Zip {
        path: path.to_owned(),
        message: e.to_string(),
    };
    let tmp = path.with_extension("pk3.tmp");
    let file = fs::File::create(&tmp).map_err(io_err(&tmp))?;
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .last_modified_time(DateTime::default())
        .unix_permissions(0o644);
    let writer = BufWriter::with_capacity(PK3_WRITE_BUF_BYTES, file);
    if let Err(e) = write_entries(ZipWriter::new(writer), files, options, &tmp, zip_err) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::rename(&tmp, path).map_err(io_err(path))
}

fn write_entries(
    mut zip: ZipWriter<BufWriter<fs::File>>,
    files: &BTreeMap<String, EntrySource>,
    options: SimpleFileOptions,
    tmp: &Path,
    zip_err: impl Fn(zip::result::ZipError) -> ModkitError,
) -> Result<(), ModkitError> {
    use std::io::Read;

    let mut copy_buf = vec![0u8; 64 * 1024];
    for (name, source) in files {
        zip.start_file(name.as_str(), options).map_err(&zip_err)?;
        match source {
            EntrySource::Bytes(bytes) => zip.write_all(bytes).map_err(io_err(tmp))?,
            EntrySource::File(src_path) => {
                let mut src = fs::File::open(src_path).map_err(io_err(src_path))?;
                loop {
                    let n = match src.read(&mut copy_buf) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                        Err(err) => return Err(io_err(src_path)(err)),
                    };
                    zip.write_all(&copy_buf[..n]).map_err(io_err(tmp))?;
                }
            }
        }
    }
    let mut writer = zip.finish().map_err(&zip_err)?;
    writer.flush().map_err(io_err(tmp))?;
    Ok(())
}

#[cfg(test)]
mod tests;

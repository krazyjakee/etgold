use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use etgold_vfs::Vfs;

pub(super) const PACK_DIR_NAME: &str = "etgold-hd";
pub(crate) const PBR_PACK_DIR_NAME: &str = "etgold-pbr";
pub(super) const PAK_FILENAME: &str = "z_etgold_hd_v1.pk3";
pub(crate) const PBR_PAK_FILENAME: &str = "z_etgold_pbr_v1.pk3";

/// Hosted HTTPS URL for `z_etgold_hd_v1.pk3` on ETGold's Cloudflare R2 mirror.
/// Override with `ETGOLD_HD_PACK_URL` at runtime for local/staging testing.
pub(super) const HOSTED_DOWNLOAD_URL: Option<&str> =
    Some("https://mirror.etgold.app/packs/z_etgold_hd_v1.pk3");
pub(super) const HOSTED_PACK_BYTES: Option<u64> = Some(540_418_257);
pub(super) const HOSTED_PACK_SHA256: Option<&str> =
    Some("f61c4d2474169f825d2e5f91749430a128545bf624bd9ad433f51ff0cd450e9f");

/// Optional hosted HTTPS URL for `z_etgold_pbr_v1.pk3` (unconfigured until pilot sign-off).
/// Override with `ETGOLD_PBR_PACK_URL` / `ETGOLD_PBR_PACK_BYTES` / `ETGOLD_PBR_PACK_SHA256`.
const HOSTED_PBR_DOWNLOAD_URL: Option<&str> = None;
const HOSTED_PBR_PACK_BYTES: Option<u64> = None;
const HOSTED_PBR_PACK_SHA256: Option<&str> = None;

pub(super) const ENV_DOWNLOAD_URL: &str = "ETGOLD_HD_PACK_URL";
pub(super) const ENV_PACK_BYTES: &str = "ETGOLD_HD_PACK_BYTES";
pub(super) const ENV_PACK_SHA256: &str = "ETGOLD_HD_PACK_SHA256";

const ENV_PBR_DOWNLOAD_URL: &str = "ETGOLD_PBR_PACK_URL";
const ENV_PBR_PACK_BYTES: &str = "ETGOLD_PBR_PACK_BYTES";
const ENV_PBR_PACK_SHA256: &str = "ETGOLD_PBR_PACK_SHA256";

pub(super) const MIB: f64 = 1024.0 * 1024.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PackRelease {
    pub(super) url: String,
    pub(super) bytes: u64,
    pub(super) sha256: String,
}

pub(super) fn parse_release_inputs(
    env_url: Option<&str>,
    env_bytes: Option<&str>,
    env_sha256: Option<&str>,
    hosted_url: Option<&str>,
    hosted_bytes: Option<u64>,
    hosted_sha256: Option<&str>,
) -> Option<(PackRelease, bool)> {
    let env_url_trimmed = env_url
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let allow_local_http = env_url_trimmed
        .as_deref()
        .is_some_and(is_local_dev_http_url);
    let url = env_url_trimmed.or_else(|| hosted_url.map(str::to_owned))?;

    let bytes = env_bytes
        .and_then(|value| value.trim().parse::<u64>().ok())
        .or(hosted_bytes)
        .filter(|&size| size > 0)?;

    let sha256 = env_sha256
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()))
        .or_else(|| hosted_sha256.map(str::to_ascii_lowercase))?;

    Some((PackRelease { url, bytes, sha256 }, allow_local_http))
}

pub(super) fn read_release_from_env(
    url_var: &str,
    bytes_var: &str,
    sha256_var: &str,
    hosted_url: Option<&str>,
    hosted_bytes: Option<u64>,
    hosted_sha256: Option<&str>,
) -> Option<(PackRelease, bool)> {
    let env_url = std::env::var(url_var).ok();
    let env_bytes = std::env::var(bytes_var).ok();
    let env_sha256 = std::env::var(sha256_var).ok();
    parse_release_inputs(
        env_url.as_deref(),
        env_bytes.as_deref(),
        env_sha256.as_deref(),
        hosted_url,
        hosted_bytes,
        hosted_sha256,
    )
}

pub(super) fn configured_release() -> Option<PackRelease> {
    read_release_from_env(
        ENV_DOWNLOAD_URL,
        ENV_PACK_BYTES,
        ENV_PACK_SHA256,
        HOSTED_DOWNLOAD_URL,
        HOSTED_PACK_BYTES,
        HOSTED_PACK_SHA256,
    )
    .map(|(release, _)| release)
}

pub(crate) fn has_configured_release() -> bool {
    configured_release().is_some()
}

fn expected_pak_bytes() -> Option<u64> {
    configured_release()
        .map(|release| release.bytes)
        .or(HOSTED_PACK_BYTES)
}

fn is_local_dev_http_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("http://127.0.0.1:")
        .or_else(|| url.strip_prefix("http://localhost:"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    !authority.is_empty()
        && !authority.contains('@')
        && authority.bytes().all(|b| b.is_ascii_digit())
}

/// Configuration and lifecycle helpers for the optional cosmetic PBR sidecar pack
/// (`z_etgold_pbr_v1.pk3`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PbrPackConfig {
    pub(crate) dir_name: &'static str,
    pub(crate) pak_filename: &'static str,
    pub(crate) release: Option<PackRelease>,
    pub(crate) allow_local_http: bool,
}

impl Default for PbrPackConfig {
    fn default() -> Self {
        Self::with_release(None, false)
    }
}

impl PbrPackConfig {
    /// Builds a [`PbrPackConfig`] with an explicit optional release (useful for offline or
    /// deterministic testing).
    #[must_use]
    pub(crate) fn with_release(release: Option<PackRelease>, allow_local_http: bool) -> Self {
        Self {
            dir_name: PBR_PACK_DIR_NAME,
            pak_filename: PBR_PAK_FILENAME,
            release,
            allow_local_http,
        }
    }

    /// Reads the PBR pack download configuration from environment overrides or compiled defaults,
    /// returning an unconfigured `release: None` when no mirror URL is set.
    #[must_use]
    pub(crate) fn from_env() -> Self {
        match read_release_from_env(
            ENV_PBR_DOWNLOAD_URL,
            ENV_PBR_PACK_BYTES,
            ENV_PBR_PACK_SHA256,
            HOSTED_PBR_DOWNLOAD_URL,
            HOSTED_PBR_PACK_BYTES,
            HOSTED_PBR_PACK_SHA256,
        ) {
            Some((release, allow_local_http)) => {
                Self::with_release(Some(release), allow_local_http)
            }
            None => Self::default(),
        }
    }

    #[must_use]
    pub(crate) fn is_configured(&self) -> bool {
        self.release.is_some()
    }

    fn root(&self, home: &Path) -> PathBuf {
        pack_root_for(home, self.dir_name)
    }

    fn expected_bytes(&self) -> Option<u64> {
        self.release
            .as_ref()
            .map(|release| release.bytes)
            .or(HOSTED_PBR_PACK_BYTES)
    }

    /// Inspects the on-disk state of the cosmetic PBR sidecar pack under `home`.
    ///
    /// Unlike `etgold-hd`, manually placed `.pk3` packs under `etgold-pbr/installed/` are active
    /// by default unless a `disabled` marker file exists.
    #[must_use]
    pub(crate) fn status(&self, home: &Path) -> PackStatus {
        let root = self.root(home);
        let installed = root.join("installed");
        if !installed.exists() {
            return if root.join("staging").exists() {
                PackStatus::Incomplete
            } else {
                PackStatus::Missing
            };
        }
        let expected = self.expected_bytes();
        let managed_pak = installed.join(self.pak_filename);
        let pak_valid = if managed_pak.exists() {
            managed_pak.metadata().is_ok_and(|meta| {
                meta.is_file() && expected.map_or(meta.len() > 0, |size| meta.len() == size)
            })
        } else if expected.is_none() {
            !list_pk3s_descending(&installed).is_empty()
        } else {
            false
        };
        if !pak_valid {
            return PackStatus::Incomplete;
        }
        if root.join("disabled").is_file() {
            PackStatus::Disabled
        } else {
            PackStatus::Enabled
        }
    }

    /// Returns `true` when an older or size-mismatched `z_etgold_pbr_v1.pk3` is present in
    /// `installed/` and needs to be re-downloaded to match the configured release.
    #[must_use]
    pub(crate) fn has_outdated_installed_pak(&self, home: &Path) -> bool {
        !home.as_os_str().is_empty()
            && self.status(home) == PackStatus::Incomplete
            && self
                .root(home)
                .join("installed")
                .join(self.pak_filename)
                .is_file()
    }

    pub(crate) fn apply_edit(&self, home: &Path, edit: PackEdit) -> io::Result<()> {
        let root = self.root(home);
        let _lock = lock_pack(&root)?;
        let disabled = root.join("disabled");
        let enabled = root.join("enabled");
        match edit {
            PackEdit::Enable => match self.status(home) {
                PackStatus::Enabled | PackStatus::Disabled => missing_ok(fs::remove_file(disabled)),
                _ => Err(io::Error::other(
                    "The PBR sidecar pack must be installed first.",
                )),
            },
            PackEdit::Disable => {
                if root.join("installed").exists() {
                    missing_ok(fs::remove_file(enabled))?;
                    File::create(disabled).map(drop)
                } else {
                    Ok(())
                }
            }
            PackEdit::Remove => {
                missing_ok(fs::remove_file(disabled))?;
                missing_ok(fs::remove_file(enabled))?;
                missing_ok(fs::remove_dir_all(root.join("installed")))?;
                missing_ok(fs::remove_dir_all(root.join("staging")))
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PackStatus {
    Missing,
    Incomplete,
    Disabled,
    Enabled,
}

pub(super) fn pack_root_for(home: &Path, dir_name: &str) -> PathBuf {
    home.join("etgold-packs").join(dir_name)
}

fn pack_root(home: &Path) -> PathBuf {
    pack_root_for(home, PACK_DIR_NAME)
}

pub(crate) fn pack_status(home: &Path) -> PackStatus {
    let root = pack_root(home);
    let installed = root.join("installed");
    if !installed.exists() {
        return if root.join("staging").exists() {
            PackStatus::Incomplete
        } else {
            PackStatus::Missing
        };
    }
    let expected = expected_pak_bytes();
    let pak_valid = installed.join(PAK_FILENAME).metadata().is_ok_and(|meta| {
        meta.is_file() && expected.map_or(meta.len() > 0, |size| meta.len() == size)
    });
    if !pak_valid {
        return PackStatus::Incomplete;
    }
    if root.join("enabled").is_file() {
        PackStatus::Enabled
    } else {
        PackStatus::Disabled
    }
}

pub(crate) fn enabled_paks(home: &Path) -> Option<[PathBuf; 1]> {
    (!home.as_os_str().is_empty() && pack_status(home) == PackStatus::Enabled)
        .then(|| [pack_root(home).join("installed").join(PAK_FILENAME)])
}

/// Returns `true` when an older or size-mismatched `z_etgold_hd_v1.pk3` is present in
/// `installed/` and needs to be re-downloaded to match the current hosted release.
pub(crate) fn has_outdated_installed_pak(home: &Path) -> bool {
    !home.as_os_str().is_empty()
        && pack_status(home) == PackStatus::Incomplete
        && pack_root(home)
            .join("installed")
            .join(PAK_FILENAME)
            .is_file()
}

/// Lists non-empty `.pk3` files directly inside `dir` in descending case-insensitive filename
/// order (matching id Tech 3 pak precedence where `z_*` overrides `a_*`).
fn list_pk3s_descending(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paks: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let meta = entry.metadata().ok()?;
            if !meta.is_file() || meta.len() == 0 {
                return None;
            }
            let name = entry.file_name().to_str()?.to_ascii_lowercase();
            name.ends_with(".pk3").then_some((name, path))
        })
        .collect();
    paks.sort_by(|a, b| b.0.cmp(&a.0));
    paks.into_iter().map(|(_, path)| path).collect()
}

/// Discovers optional cosmetic PBR sidecar `.pk3` archives under `<home>/etgold-packs/`
/// strictly outside `etgold_vfs::Vfs` pure-server checksums:
///
/// 1. `<home>/etgold-packs/etgold-pbr/installed/*.pk3` (highest `.pk3` precedence, unless
///    `<home>/etgold-packs/etgold-pbr/disabled` is present),
/// 2. `<home>/etgold-packs/etgold-hd/installed/*.pk3` when the HD pack is enabled
///    (`<home>/etgold-packs/etgold-hd/enabled` is present).
#[must_use]
pub(crate) fn cosmetic_pbr_pack_paks(home: &Path) -> Vec<PathBuf> {
    if home.as_os_str().is_empty() {
        return Vec::new();
    }
    let packs_root = home.join("etgold-packs");
    let mut paks = Vec::new();
    let pbr_root = packs_root.join(PBR_PACK_DIR_NAME);
    if !pbr_root.join("disabled").is_file() {
        paks.extend(list_pk3s_descending(&pbr_root.join("installed")));
    }
    let hd_root = packs_root.join(PACK_DIR_NAME);
    if hd_root.join("enabled").is_file() {
        paks.extend(list_pk3s_descending(&hd_root.join("installed")));
    }
    paks
}

/// Live mount status of an enabled HD texture pack in the currently mounted VFS. The VFS keeps
/// the pack active on `sv_pure 1` servers too (images only, never reported to the server).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActivePackState {
    /// All pack archives are mounted and active in the current VFS.
    Active,
    /// Pack is enabled on disk, but not mounted (or not active) in the current VFS.
    NotMounted,
}

/// Inspects whether the enabled HD pack archive is actually active in `vfs`.
#[must_use]
pub(crate) fn active_pack_state(home: &Path, vfs: &Vfs) -> Option<ActivePackState> {
    let paks = enabled_paks(home)?;
    let all_active = paks
        .iter()
        .all(|path| vfs.is_pak_path_active(path) == Some(true));
    Some(if all_active {
        ActivePackState::Active
    } else {
        ActivePackState::NotMounted
    })
}

pub(super) fn lock_pack(root: &Path) -> io::Result<File> {
    fs::create_dir_all(root)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join("lock"))?;
    lock.try_lock().map_err(io::Error::from)?;
    Ok(lock)
}

pub(super) fn missing_ok(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

#[derive(Clone, Copy)]
pub(crate) enum PackEdit {
    Enable,
    Disable,
    Remove,
}

impl PackEdit {
    pub(super) fn apply(self, home: &Path) -> io::Result<()> {
        let root = pack_root(home);
        let _lock = lock_pack(&root)?;
        let enabled = root.join("enabled");
        match self {
            Self::Enable => match pack_status(home) {
                PackStatus::Enabled | PackStatus::Disabled => File::create(enabled).map(drop),
                _ => Err(io::Error::other(
                    "The texture pack must be installed first.",
                )),
            },
            Self::Disable => missing_ok(fs::remove_file(enabled)),
            Self::Remove => {
                missing_ok(fs::remove_file(enabled))?;
                missing_ok(fs::remove_dir_all(root.join("installed")))?;
                missing_ok(fs::remove_dir_all(root.join("staging")))
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum PackKind {
    Hd,
    Pbr,
}

impl PackKind {
    pub(super) const fn worker_name(self) -> &'static str {
        match self {
            Self::Hd => "etgold-hd-textures",
            Self::Pbr => "etgold-pbr-sidecars",
        }
    }

    pub(super) const fn install_fail_msg(self) -> &'static str {
        match self {
            Self::Hd => "Could not install HD textures",
            Self::Pbr => "Could not install PBR sidecar pack",
        }
    }

    pub(super) const fn installing_label(self) -> &'static str {
        match self {
            Self::Hd => "Installing HD textures…",
            Self::Pbr => "Installing PBR sidecar pack…",
        }
    }

    pub(super) const fn pending_label(self) -> &'static str {
        match self {
            Self::Hd => "Finishing texture pack changes…",
            Self::Pbr => "Finishing PBR pack changes…",
        }
    }
}

//! Decide how this copy updates ([`plan`]), replace it ([`install`]) and tidy up afterwards
//! ([`clean_previous`]). Adapted from `w2-update`'s `install.rs` and `synbad-update`'s bundle
//! swap.
//!
//! New files are written beside the old ones first, so a failure leaves the install as it was.
//! The running binary is then swapped by rename: Unix keeps the open file alive, and Windows
//! allows renaming (not deleting) a running `.exe`, so the old one is left as `.old` and removed
//! on the next launch. On macOS the whole `ETGold.app` is swapped after its Developer ID
//! signature verifies, keeping the signature and sealed resources intact. An Inno Setup install
//! is upgraded by its own new, verified installer instead.
use crate::archive::StagedEntry;
use crate::{Entry, INSTALLER_PREFIX, Os, Platform};
use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Staged `.app` bundles beside the installed one.
pub(crate) const STAGED_APP: &str = ".etgold-update-";
/// Replaced `.app` bundles waiting to be removed.
pub(crate) const OLD_APP: &str = ".etgold-old-";
/// Temporary names of refreshed documents (`.<name>.etgold-new`).
const STAGED_FILE_SUFFIX: &str = ".etgold-new";
/// Install roots a package manager or system image owns.
const MANAGED_ROOTS: [&str; 5] = ["/usr", "/opt", "/nix", "/snap", "/app"];

const DEVELOPER_BUILD: &str = "This is a development build (run from a Cargo target folder); \
                               development builds never replace themselves.";

/// What gets replaced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A portable folder (`.tgz` / `.zip`): the binary is swapped and the bundled documents
    /// beside it refreshed.
    Portable(PathBuf),
    /// `~/.local/bin/etgold` installed by `dist/linux/install.sh`: only the binary is swapped,
    /// and desktop integration files already present under `data_home` are refreshed.
    UserLocal { exe: PathBuf, data_home: PathBuf },
    /// A macOS `ETGold.app` bundle, swapped whole.
    Bundle(PathBuf),
}

/// Whether, and how, this install can update itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Install {
    InPlace(Target),
    /// Installed by the Inno Setup installer: run the new verified installer unattended, then
    /// quit so it can replace the files. `all_users` when installed under Program Files.
    Installer {
        all_users: bool,
    },
    /// Why the player must download the release themselves.
    Manual(String),
}

impl Install {
    /// Whether ETGold can install the update itself.
    #[must_use]
    pub fn is_automatic(&self) -> bool {
        !matches!(self, Self::Manual(_))
    }
}

/// What [`plan_in`] knows about the machine. [`Environment::current`] reads the real one; tests
/// describe others.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Environment {
    /// The release platform, `None` when none is built for this one.
    pub platform: Option<Platform>,
    /// `$HOME`.
    pub home: Option<PathBuf>,
    /// `$XDG_DATA_HOME`, else `$HOME/.local/share`.
    pub data_home: Option<PathBuf>,
    /// `%LOCALAPPDATA%` (Inno Setup's per-user `{autopf}` is `%LOCALAPPDATA%\Programs`).
    pub local_app_data: Option<PathBuf>,
    /// `%ProgramFiles%`, `%ProgramW6432%` and `%ProgramFiles(x86)%`.
    pub program_files: Vec<PathBuf>,
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

impl Environment {
    /// This machine.
    #[must_use]
    pub fn current() -> Self {
        let home = env_path("HOME");
        let data_home = env_path("XDG_DATA_HOME")
            .or_else(|| home.as_ref().map(|home| home.join(".local").join("share")));
        Self {
            platform: Platform::current(),
            home,
            data_home,
            local_app_data: env_path("LOCALAPPDATA"),
            program_files: ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"]
                .into_iter()
                .filter_map(env_path)
                .collect(),
        }
    }
}

/// A client run from a Cargo target folder (`CACHEDIR.TAG`): never replaced by a release.
#[must_use]
pub fn developer_build(exe: &Path) -> bool {
    exe.ancestors()
        .skip(1)
        .any(|folder| folder.join("CACHEDIR.TAG").is_file())
}

/// The enclosing `.app` of a macOS client.
pub(crate) fn app_root(exe: &Path) -> Option<&Path> {
    exe.ancestors().skip(1).find(|path| {
        path.extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("app"))
    })
}

/// Windows paths compare without case and with either separator.
fn windows_key(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_lowercase()
}

fn windows_within(path: &Path, root: &Path) -> bool {
    let (path, root) = (windows_key(path), windows_key(root));
    !root.is_empty() && (path == root || path.starts_with(&format!("{root}/")))
}

/// An Inno Setup install: `unins000.exe` beside the client, or Inno's default
/// `{autopf}\ETGold` folder. Returns whether it is an all-users (Program Files) install.
fn inno_install(folder: &Path, env: &Environment) -> Option<bool> {
    let uninstaller = fs::read_dir(folder).is_ok_and(|children| {
        children.flatten().any(|child| {
            let name = child.file_name().to_string_lossy().to_ascii_lowercase();
            name.len() == "unins000.exe".len()
                && name.starts_with("unins")
                && name.ends_with(".exe")
                && name
                    .get(5..8)
                    .is_some_and(|digits| digits.bytes().all(|byte| byte.is_ascii_digit()))
        })
    });
    let key = windows_key(folder);
    let default_folder = env
        .local_app_data
        .iter()
        .map(|local| local.join("Programs"))
        .chain(env.program_files.iter().cloned())
        .any(|root| key == windows_key(&root.join("ETGold")));
    let all_users = env
        .program_files
        .iter()
        .any(|root| windows_within(folder, root));
    (uninstaller || default_folder).then_some(all_users)
}

fn writable(folder: &Path) -> bool {
    let probe = folder.join(format!(".etgold-write-test-{}", std::process::id()));
    let created = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok();
    let _ = fs::remove_file(&probe);
    created
}

fn in_place_if_writable(folder: &Path, target: Target) -> Install {
    if writable(folder) {
        Install::InPlace(target)
    } else {
        Install::Manual(format!(
            "ETGold's folder ({}) is read-only, so download the new release yourself.",
            folder.display()
        ))
    }
}

/// Decide how `exe` would be updated on this machine, before anything is downloaded.
#[must_use]
pub fn plan(exe: &Path) -> Install {
    plan_in(exe, &Environment::current())
}

/// [`plan`] for a described machine.
#[must_use]
pub fn plan_in(exe: &Path, env: &Environment) -> Install {
    if developer_build(exe) {
        return Install::Manual(DEVELOPER_BUILD.to_owned());
    }
    let Some(platform) = env.platform else {
        return Install::Manual(crate::NO_PLATFORM.to_owned());
    };
    let Some(folder) = exe.parent().filter(|folder| !folder.as_os_str().is_empty()) else {
        return Install::Manual("Could not find ETGold's folder.".to_owned());
    };
    match platform.os {
        Os::Linux => {
            if let Some(root) = MANAGED_ROOTS.iter().find(|root| exe.starts_with(root)) {
                return Install::Manual(format!(
                    "ETGold is installed under {root}, which a package manager or system image \
                     manages, so update it there or download the new release yourself."
                ));
            }
            let user_bin = env
                .home
                .as_ref()
                .map(|home| home.join(".local").join("bin"));
            let target = match (user_bin, &env.data_home) {
                (Some(bin), Some(data_home)) if folder == bin.as_path() => Target::UserLocal {
                    exe: exe.to_path_buf(),
                    data_home: data_home.clone(),
                },
                _ => Target::Portable(exe.to_path_buf()),
            };
            in_place_if_writable(folder, target)
        }
        Os::Windows => match inno_install(folder, env) {
            Some(all_users) => Install::Installer { all_users },
            None => in_place_if_writable(folder, Target::Portable(exe.to_path_buf())),
        },
        Os::MacOs => {
            let Some(app) = app_root(exe) else {
                return Install::Manual(
                    "Only ETGold.app updates itself on macOS, so download the new release \
                     yourself."
                        .to_owned(),
                );
            };
            match app.parent() {
                Some(parent) => in_place_if_writable(parent, Target::Bundle(app.to_path_buf())),
                None => Install::Manual("Could not find ETGold.app's folder.".to_owned()),
            }
        }
    }
}

fn io(what: &str, path: &Path, error: std::io::Error) -> String {
    format!("Could not {what} {}: {error}", path.display())
}

fn write_file(path: &Path, data: &[u8], mode: u32) -> Result<(), String> {
    let mut file = fs::File::create(path).map_err(|error| io("write", path, error))?;
    file.write_all(data)
        .and_then(|()| file.sync_all())
        .map_err(|error| io("write", path, error))?;
    set_mode(path, mode)
}

fn copy_file_with_mode(src: &Path, dst: &Path, mode: u32) -> Result<(), String> {
    let mut reader = fs::File::open(src).map_err(|error| io("read", src, error))?;
    let mut file = fs::File::create(dst).map_err(|error| io("write", dst, error))?;
    {
        let mut writer = BufWriter::with_capacity(64 * 1024, &mut file);
        io::copy(&mut reader, &mut writer).map_err(|error| io("write", dst, error))?;
        writer.flush().map_err(|error| io("write", dst, error))?;
    }
    file.sync_all().map_err(|error| io("write", dst, error))?;
    set_mode(dst, mode)
}

fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|error| io("set permissions on", path, error))?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

fn rename(from: &Path, to: &Path) -> Result<(), String> {
    fs::rename(from, to).map_err(|error| io("replace", to, error))
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn mismatch() -> String {
    "The download does not match this kind of install; nothing was replaced.".to_owned()
}

/// Write `data` to `path` through a sibling temporary file and a rename.
fn replace_file(path: &Path, data: &[u8], mode: u32) -> Result<(), String> {
    let folder = path.parent().ok_or_else(mismatch)?;
    fs::create_dir_all(folder).map_err(|error| io("create", folder, error))?;
    let temporary = folder.join(format!(".{}{STAGED_FILE_SUFFIX}", file_name(path)));
    write_file(&temporary, data, mode)?;
    rename(&temporary, path).inspect_err(|_| {
        let _ = fs::remove_file(&temporary);
    })
}

/// Stream-copy `src` to `dst` through a sibling temporary file and an atomic rename.
fn replace_file_from(src: &Path, dst: &Path, mode: u32) -> Result<(), String> {
    let folder = dst.parent().ok_or_else(mismatch)?;
    fs::create_dir_all(folder).map_err(|error| io("create", folder, error))?;
    let temporary = folder.join(format!(".{}{STAGED_FILE_SUFFIX}", file_name(dst)));
    copy_file_with_mode(src, &temporary, mode)?;
    rename(&temporary, dst).inspect_err(|_| {
        let _ = fs::remove_file(&temporary);
    })
}

/// Paths an archive must never write: player data that could share a portable folder.
fn protected(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let first = lower.split('/').next().unwrap_or_default();
    matches!(first, "etmain" | "legacy" | "profiles")
        || lower.ends_with(".pk3")
        || lower.ends_with(".cfg")
}

/// Entries relative to the archive's single top folder, when it has one
/// (`etgold-linux-x86_64/etgold` becomes `etgold`).
fn strip_top_folder(entries: &[Entry]) -> Vec<(&str, &Entry)> {
    let top = entries
        .first()
        .and_then(|entry| entry.path.split_once('/'))
        .map(|(top, _)| top);
    let shared = top.filter(|top| {
        entries.iter().all(|entry| {
            entry
                .path
                .strip_prefix(top)
                .is_some_and(|rest| rest.starts_with('/'))
        })
    });
    entries
        .iter()
        .map(|entry| match shared {
            Some(top) => (&entry.path[top.len() + 1..], entry),
            None => (entry.path.as_str(), entry),
        })
        .collect()
}

fn strip_top_folder_staged(entries: &[StagedEntry]) -> Vec<(&str, &StagedEntry)> {
    let top = entries
        .first()
        .and_then(|entry| entry.path.split_once('/'))
        .map(|(top, _)| top);
    let shared = top.filter(|top| {
        entries.iter().all(|entry| {
            entry
                .path
                .strip_prefix(top)
                .is_some_and(|rest| rest.starts_with('/'))
        })
    });
    entries
        .iter()
        .map(|entry| match shared {
            Some(top) => (&entry.path[top.len() + 1..], entry),
            None => (entry.path.as_str(), entry),
        })
        .collect()
}

/// Put `entries` (a verified, unpacked release archive) in place of `target`. On macOS the
/// staged `ETGold.app` must pass `codesign --verify --deep --strict` first.
pub fn install(target: &Target, entries: &[Entry], platform: Platform) -> Result<(), String> {
    install_with(target, entries, platform, &verify_signature)
}

pub(crate) fn install_with(
    target: &Target,
    entries: &[Entry],
    platform: Platform,
    verify: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    match target {
        Target::Portable(exe) => install_binary(exe, entries, platform, None),
        Target::UserLocal { exe, data_home } => {
            install_binary(exe, entries, platform, Some(data_home.as_path()))
        }
        Target::Bundle(app) => install_bundle(app, entries, platform, verify),
    }
}

/// Stream-install a verified archive already extracted to `staging_root` on disk.
pub(crate) fn install_extracted(
    target: &Target,
    staging_root: &Path,
    entries: &[StagedEntry],
    platform: Platform,
) -> Result<(), String> {
    install_extracted_with(target, staging_root, entries, platform, &verify_signature)
}

pub(crate) fn install_extracted_with(
    target: &Target,
    staging_root: &Path,
    entries: &[StagedEntry],
    platform: Platform,
    verify: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    match target {
        Target::Portable(exe) => {
            install_binary_extracted(exe, staging_root, entries, platform, None)
        }
        Target::UserLocal { exe, data_home } => {
            install_binary_extracted(exe, staging_root, entries, platform, Some(data_home))
        }
        Target::Bundle(app) => {
            install_bundle_extracted(app, staging_root, entries, platform, verify)
        }
    }
}

/// Swap the staged binary in: an atomic rename on Unix; on Windows the running `.exe` is
/// renamed to `.old` first and restored if the second rename fails.
pub(crate) fn swap(exe: &Path, staged: &Path, os: Os) -> Result<(), String> {
    if os != Os::Windows {
        return rename(staged, exe);
    }
    let old = exe.with_file_name(format!("{}.old", file_name(exe)));
    let _ = fs::remove_file(&old);
    rename(exe, &old)?;
    if let Err(error) = rename(staged, exe) {
        let _ = fs::rename(&old, exe);
        return Err(error);
    }
    Ok(())
}

fn install_binary(
    exe: &Path,
    entries: &[Entry],
    platform: Platform,
    desktop: Option<&Path>,
) -> Result<(), String> {
    let entries = strip_top_folder(entries);
    let binary = platform.binary_name();
    let mut clients = entries.iter().filter(|(path, _)| *path == binary);
    let (Some((_, client)), None) = (clients.next(), clients.next()) else {
        return Err(mismatch());
    };
    if client.data.is_empty() {
        return Err(mismatch());
    }
    let others: Vec<_> = entries.iter().filter(|(path, _)| *path != binary).collect();
    if others.iter().any(|(path, _)| protected(path)) {
        return Err(mismatch());
    }
    let folder = exe.parent().ok_or_else(mismatch)?;
    let staged = folder.join(format!(".{}.new", file_name(exe)));
    write_file(&staged, &client.data, 0o755)?;
    let result = match desktop {
        None => refresh_portable(folder, &others),
        Some(data_home) => refresh_desktop(data_home, exe, &others),
    }
    .and_then(|()| swap(exe, &staged, platform.os));
    if result.is_err() {
        let _ = fs::remove_file(&staged);
    }
    result
}

/// Refresh the documents shipped beside a portable binary.
fn refresh_portable(folder: &Path, entries: &[&(&str, &Entry)]) -> Result<(), String> {
    for (path, entry) in entries {
        replace_file(&folder.join(path), &entry.data, entry.mode)?;
    }
    Ok(())
}

/// Refresh the `share/` files `dist/linux/install.sh` installed (launcher, AppStream metadata,
/// icons), only where they are already present.
fn refresh_desktop(
    data_home: &Path,
    exe: &Path,
    entries: &[&(&str, &Entry)],
) -> Result<(), String> {
    for (path, entry) in entries {
        let Some(relative) = path.strip_prefix("share/") else {
            continue;
        };
        let destination = data_home.join(relative);
        if !destination.is_file() {
            continue;
        }
        let data = if relative == "applications/etgold.desktop" {
            launcher_for(&entry.data, exe)
        } else {
            entry.data.clone()
        };
        replace_file(&destination, &data, 0o644)?;
    }
    Ok(())
}

/// `install.sh` points the launcher's `Exec=` at the absolute binary path.
fn launcher_for(desktop: &[u8], exe: &Path) -> Vec<u8> {
    let text = String::from_utf8_lossy(desktop);
    let mut out = String::with_capacity(text.len() + 64);
    for line in text.lines() {
        if line == "Exec=etgold %u" {
            out.push_str(&format!("Exec={} %u", exe.display()));
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out.into_bytes()
}

fn install_bundle(
    app: &Path,
    entries: &[Entry],
    platform: Platform,
    verify: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let bundle = entries
        .first()
        .and_then(|entry| entry.path.split_once('/'))
        .map(|(bundle, _)| bundle)
        .filter(|bundle| bundle.ends_with(".app"))
        .ok_or_else(mismatch)?;
    let parent = app.parent().ok_or_else(mismatch)?;
    let id = std::process::id();
    let staged = parent.join(format!("{STAGED_APP}{id}.app"));
    let old = parent.join(format!("{OLD_APP}{id}.app"));
    let _ = fs::remove_dir_all(&staged);
    let _ = fs::remove_dir_all(&old);
    let result = stage_bundle(&staged, bundle, entries, platform)
        .and_then(|()| verify(&staged))
        .and_then(|()| {
            rename(app, &old)?;
            if let Err(error) = rename(&staged, app) {
                let _ = fs::rename(&old, app);
                return Err(error);
            }
            Ok(())
        });
    if result.is_err() {
        let _ = fs::remove_dir_all(&staged);
    }
    let _ = fs::remove_dir_all(&old);
    result
}

/// Unpack `entries` (all under `bundle/`) into `staged` and check it looks like ETGold.app.
fn stage_bundle(
    staged: &Path,
    bundle: &str,
    entries: &[Entry],
    platform: Platform,
) -> Result<(), String> {
    for entry in entries {
        let relative = entry
            .path
            .strip_prefix(bundle)
            .and_then(|path| path.strip_prefix('/'))
            .ok_or_else(mismatch)?;
        let path = staged.join(relative);
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder).map_err(|error| io("create", folder, error))?;
        }
        write_file(&path, &entry.data, entry.mode)?;
    }
    let binary = staged
        .join("Contents")
        .join("MacOS")
        .join(platform.binary_name());
    if !binary.is_file() || !staged.join("Contents").join("Info.plist").is_file() {
        return Err(mismatch());
    }
    Ok(())
}

fn install_binary_extracted(
    exe: &Path,
    staging_root: &Path,
    entries: &[StagedEntry],
    platform: Platform,
    desktop: Option<&Path>,
) -> Result<(), String> {
    let entries = strip_top_folder_staged(entries);
    let binary = platform.binary_name();
    let mut clients = entries.iter().filter(|(path, _)| *path == binary);
    let (Some((_, client)), None) = (clients.next(), clients.next()) else {
        return Err(mismatch());
    };
    if client.size == 0 {
        return Err(mismatch());
    }
    let others: Vec<_> = entries.iter().filter(|(path, _)| *path != binary).collect();
    if others.iter().any(|(path, _)| protected(path)) {
        return Err(mismatch());
    }
    let folder = exe.parent().ok_or_else(mismatch)?;
    let staged = folder.join(format!(".{}.new", file_name(exe)));
    copy_file_with_mode(&staging_root.join(&client.path), &staged, 0o755)?;
    let result = match desktop {
        None => refresh_portable_extracted(folder, staging_root, &others),
        Some(data_home) => refresh_desktop_extracted(data_home, exe, staging_root, &others),
    }
    .and_then(|()| swap(exe, &staged, platform.os));
    if result.is_err() {
        let _ = fs::remove_file(&staged);
    }
    result
}

fn refresh_portable_extracted(
    folder: &Path,
    staging_root: &Path,
    entries: &[&(&str, &StagedEntry)],
) -> Result<(), String> {
    for (path, entry) in entries {
        replace_file_from(
            &staging_root.join(&entry.path),
            &folder.join(path),
            entry.mode,
        )?;
    }
    Ok(())
}

fn refresh_desktop_extracted(
    data_home: &Path,
    exe: &Path,
    staging_root: &Path,
    entries: &[&(&str, &StagedEntry)],
) -> Result<(), String> {
    for (path, entry) in entries {
        let Some(relative) = path.strip_prefix("share/") else {
            continue;
        };
        let destination = data_home.join(relative);
        if !destination.is_file() {
            continue;
        }
        let src = staging_root.join(&entry.path);
        if relative == "applications/etgold.desktop" {
            let desktop = fs::read(&src).map_err(|error| io("read", &src, error))?;
            let data = launcher_for(&desktop, exe);
            replace_file(&destination, &data, 0o644)?;
        } else {
            replace_file_from(&src, &destination, 0o644)?;
        }
    }
    Ok(())
}

fn install_bundle_extracted(
    app: &Path,
    staging_root: &Path,
    entries: &[StagedEntry],
    platform: Platform,
    verify: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let bundle = entries
        .first()
        .and_then(|entry| entry.path.split_once('/'))
        .map(|(bundle, _)| bundle)
        .filter(|bundle| bundle.ends_with(".app"))
        .ok_or_else(mismatch)?;
    let parent = app.parent().ok_or_else(mismatch)?;
    let id = std::process::id();
    let staged = parent.join(format!("{STAGED_APP}{id}.app"));
    let old = parent.join(format!("{OLD_APP}{id}.app"));
    let _ = fs::remove_dir_all(&staged);
    let _ = fs::remove_dir_all(&old);
    let result = stage_bundle_extracted(&staged, staging_root, bundle, entries, platform)
        .and_then(|()| verify(&staged))
        .and_then(|()| {
            rename(app, &old)?;
            if let Err(error) = rename(&staged, app) {
                let _ = fs::rename(&old, app);
                return Err(error);
            }
            Ok(())
        });
    if result.is_err() {
        let _ = fs::remove_dir_all(&staged);
    }
    let _ = fs::remove_dir_all(&old);
    result
}

fn stage_bundle_extracted(
    staged: &Path,
    staging_root: &Path,
    bundle: &str,
    entries: &[StagedEntry],
    platform: Platform,
) -> Result<(), String> {
    for entry in entries {
        let relative = entry
            .path
            .strip_prefix(bundle)
            .and_then(|path| path.strip_prefix('/'))
            .ok_or_else(mismatch)?;
        let path = staged.join(relative);
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder).map_err(|error| io("create", folder, error))?;
        }
        copy_file_with_mode(&staging_root.join(&entry.path), &path, entry.mode)?;
    }
    let binary = staged
        .join("Contents")
        .join("MacOS")
        .join(platform.binary_name());
    if !binary.is_file() || !staged.join("Contents").join("Info.plist").is_file() {
        return Err(mismatch());
    }
    Ok(())
}

/// `/usr/bin/codesign --verify --deep --strict` on a staged bundle (macOS only).
fn verify_signature(app: &Path) -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Ok(());
    }
    let output = Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(app)
        .output()
        .map_err(|error| format!("Could not run codesign: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "The downloaded ETGold.app failed code signature verification ({}); nothing was \
             replaced.",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// A downloaded installer in the temporary folder.
pub(crate) fn downloaded_installer(name: &str) -> bool {
    name.starts_with(INSTALLER_PREFIX) && name.ends_with("-setup.exe")
}

/// Remove what an earlier update left behind: the old Windows binary, a staged binary or
/// document, a downloaded installer, and any staged or replaced app bundle. Returns how many
/// items were removed.
pub fn clean_previous(exe: &Path) -> usize {
    clean_previous_in(exe, &std::env::temp_dir())
}

/// [`clean_previous`] with downloaded installers looked for in `temp`.
pub fn clean_previous_in(exe: &Path, temp: &Path) -> usize {
    let mut removed = 0;
    if let Ok(children) = fs::read_dir(temp) {
        for child in children.flatten() {
            let name = child.file_name().to_string_lossy().into_owned();
            if downloaded_installer(&name)
                && child.file_type().is_ok_and(|kind| kind.is_file())
                && fs::remove_file(child.path()).is_ok()
            {
                removed += 1;
            }
        }
    }
    if let Some(folder) = exe.parent() {
        let name = file_name(exe);
        for leftover in [
            folder.join(format!("{name}.old")),
            folder.join(format!(".{name}.new")),
        ] {
            if fs::remove_file(leftover).is_ok() {
                removed += 1;
            }
        }
        if let Ok(children) = fs::read_dir(folder) {
            for child in children.flatten() {
                let name = child.file_name().to_string_lossy().into_owned();
                if name.starts_with('.')
                    && name.ends_with(STAGED_FILE_SUFFIX)
                    && fs::remove_file(child.path()).is_ok()
                {
                    removed += 1;
                }
            }
        }
    }
    if let Some(parent) = app_root(exe).and_then(Path::parent)
        && let Ok(children) = fs::read_dir(parent)
    {
        for child in children.flatten() {
            let name = child.file_name().to_string_lossy().into_owned();
            if (name.starts_with(STAGED_APP) || name.starts_with(OLD_APP))
                && name.ends_with(".app")
                && fs::remove_dir_all(child.path()).is_ok()
            {
                removed += 1;
            }
        }
    }
    removed
}

/// Inno Setup's unattended upgrade flags: no prompts or restart, close running copies, and
/// keep the existing per-user / all-users install mode.
#[must_use]
pub fn installer_args(all_users: bool) -> Vec<&'static str> {
    vec![
        "/SP-",
        "/SILENT",
        "/SUPPRESSMSGBOXES",
        "/NORESTART",
        "/CLOSEAPPLICATIONS",
        if all_users {
            "/ALLUSERS"
        } else {
            "/CURRENTUSER"
        },
    ]
}

/// The command [`restart`] spawns: `exe` with this session's arguments and the handoff pid.
#[must_use]
pub fn restart_command(exe: &Path) -> Command {
    let mut command = Command::new(exe);
    command
        .args(std::env::args_os().skip(1))
        .env(crate::HANDOFF_PID_ENV, std::process::id().to_string());
    command
}

/// Start the verified Inno Setup installer and return at once: the caller should quit so its
/// files are free to replace. The installer relaunches ETGold when it finishes.
pub fn run_installer(setup: &Path, all_users: bool) -> Result<(), String> {
    if !cfg!(windows) {
        return Err("Only the Windows release updates through an installer.".to_owned());
    }
    Command::new(setup)
        .args(installer_args(all_users))
        .spawn()
        .map(drop)
        .map_err(|error| format!("Could not start the ETGold installer: {error}"))
}

/// Start the updated client with this session's arguments; the caller then quits.
///
/// The child gets [`crate::HANDOFF_PID_ENV`] so this exiting session's `profile.pid` is not
/// taken for a crash. Callers should still flush their config and release the pid first.
pub fn restart(exe: &Path) -> Result<(), String> {
    restart_command(exe)
        .spawn()
        .map(drop)
        .map_err(|error| format!("Could not start the updated ETGold: {error}"))
}

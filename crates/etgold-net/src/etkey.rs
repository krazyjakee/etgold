//! `etkey` persistence and ET-compatible `cl_guid` derivation.
//!
//! Mirrors ET:Legacy `CL_GenerateETKey` / `CL_UpdateGUID` (`client/cl_main.c`) and
//! `Com_MD5FileETCompat` (`qcommon/md5.c`): the 28-byte `etkey` lives at
//! `<fs_homepath>/etmain/etkey`, and the GUID is
//! `upper(md5_seed(0x00051a56, md5_seed(0x00b684a3, etkey[10..28])))`.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use etgold_cvar::{CvarError, CvarFlags, CvarRegistry, InfoString};

use crate::entropy::{random_u32, random_u64};
use crate::error::NetError;
use crate::md5::{Md5, to_hex_lower};

/// Key file name (`ETKEY_FILE`).
pub const ETKEY_FILE: &str = "etkey";
/// Exact number of bytes written / minimum number required (`ETKEY_SIZE`).
pub const ETKEY_SIZE: usize = 28;
/// Fixed prefix of generated keys.
pub const ETKEY_PREFIX: &str = "0000001002";
/// Mod directory the key is stored under (`BASEGAME`).
pub const ETKEY_GAME_DIR: &str = "etmain";
/// `cl_guid` value used when the key is missing or too short.
pub const UNKNOWN_GUID: &str = "unknown";
/// Name of the read-only userinfo cvar holding the GUID.
pub const CL_GUID_CVAR: &str = "cl_guid";
/// silEnT mod persistent identity file (`<fs_homepath>/silent/silent.dat`).
pub const SILENT_DAT_FILE: &str = "silent.dat";
/// silEnT mod userinfo GUID cvar (`sil_guid`).
pub const SIL_GUID_CVAR: &str = "sil_guid";
/// N!tmod persistent identity file (`<fs_homepath>/nitmod/nitmod.dat`).
pub const NITMOD_DAT_FILE: &str = "nitmod.dat";
/// N!tmod userinfo GUID cvar (`n_guid`).
pub const N_GUID_CVAR: &str = "n_guid";
/// ETPro userinfo GUID cvar (`etpro_guid`).
pub const ETPRO_GUID_CVAR: &str = "etpro_guid";
/// Largest etkey file read; real keys are [`ETKEY_SIZE`] bytes, so anything bigger is rejected
/// instead of being loaded into memory.
pub const ETKEY_MAX_FILE_SIZE: usize = 1024;

const GUID_SEED_1: u32 = 0x00b6_84a3;
const GUID_SEED_2: u32 = 0x0005_1a56;

/// `<home_path>/etmain/etkey` (`FS_SV_FOpenFileRead(BASEGAME "/" ETKEY_FILE)`).
#[must_use]
pub fn etkey_path(home_path: &Path) -> PathBuf {
    home_path.join(ETKEY_GAME_DIR).join(ETKEY_FILE)
}

/// Format an etkey (`"0000001002%04i%02i%02i%02i%02i%02i%04i"`), always [`ETKEY_SIZE`] bytes for
/// four-digit years.
#[must_use]
pub fn format_etkey(
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    last: u32,
) -> String {
    format!(
        "{ETKEY_PREFIX}{year:04}{month:02}{day:02}{hour:02}{minute:02}{second:02}{:04}",
        last % 10_000
    )
}

/// Generate a fresh etkey from the current (UTC) time and a random four-digit suffix.
///
/// ET:Legacy uses local time; the date part only serves as an entropy/uniqueness source.
#[must_use]
pub fn generate_etkey() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (year, month, day) = civil_from_days((secs / 86_400) as i64);
    let tod = secs % 86_400;
    format_etkey(
        year,
        month,
        day,
        (tod / 3600) as u32,
        ((tod / 60) % 60) as u32,
        (tod % 60) as u32,
        random_u32() % 10_000,
    )
}

/// Convert days since 1970-01-01 to a proleptic Gregorian `(year, month, day)`.
pub(crate) fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = (yoe + era * 400 + i64::from(month <= 2)) as i32;
    (year, month, day)
}

fn md5_seed_hex(seed: u32, data: &[u8]) -> String {
    let mut h = Md5::with_seed(seed);
    h.update(data);
    to_hex_lower(&h.finalize())
}

/// Derive the 32-char uppercase GUID from raw etkey bytes (`Com_MD5FileETCompat`).
///
/// Returns `None` when fewer than [`ETKEY_SIZE`] bytes are supplied. Only bytes `10..28` are
/// hashed; the C code copies them into a NUL-terminated buffer, so an embedded NUL truncates.
#[must_use]
pub fn guid_from_etkey(etkey: &[u8]) -> Option<String> {
    if etkey.len() < ETKEY_SIZE {
        return None;
    }
    let key = &etkey[10..28];
    let key = key.split(|&b| b == 0).next().unwrap_or_default();
    let first = md5_seed_hex(GUID_SEED_1, key);
    Some(md5_seed_hex(GUID_SEED_2, first.as_bytes()).to_ascii_uppercase())
}

/// Read the etkey under `home_path`, generating and writing a new one if the file is missing or
/// empty (`CL_GenerateETKey`). Returns the key bytes as stored.
pub fn load_or_generate_etkey(home_path: &Path) -> Result<Vec<u8>, NetError> {
    let path = etkey_path(home_path);
    match read_etkey_file(&path) {
        Ok(bytes) if !bytes.is_empty() => return Ok(bytes),
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    let key = generate_etkey();
    write_etkey(&path, key.as_bytes())?;
    Ok(key.into_bytes())
}

/// Resolve `cl_guid` for `home_path` (`CL_GenerateETKey` + `CL_UpdateGUID`): generate the key if
/// needed, then derive the GUID, or [`UNKNOWN_GUID`] if the stored key is too short.
pub fn load_guid(home_path: &Path) -> Result<String, NetError> {
    let key = load_or_generate_etkey(home_path)?;
    Ok(guid_from_etkey(&key).unwrap_or_else(|| UNKNOWN_GUID.to_owned()))
}

/// Copy an existing ET / ET:Legacy etkey from `source` into `home_path` so the player keeps their
/// identity. Fails if the source is shorter than [`ETKEY_SIZE`] bytes, or if a different key is
/// already present and `overwrite` is `false`. Returns the GUID of the imported key.
pub fn import_etkey(source: &Path, home_path: &Path, overwrite: bool) -> Result<String, NetError> {
    let bytes = read_etkey_file(source)?;
    let guid = guid_from_etkey(&bytes).ok_or_else(|| {
        NetError::InvalidEtkey(format!(
            "{} is {} bytes, expected at least {ETKEY_SIZE}",
            source.display(),
            bytes.len()
        ))
    })?;
    let target = etkey_path(home_path);
    if !overwrite
        && let Ok(existing) = read_etkey_file(&target)
        && !existing.is_empty()
        && existing != bytes
    {
        return Err(NetError::InvalidEtkey(format!(
            "{} already exists",
            target.display()
        )));
    }
    write_etkey(&target, &bytes)?;
    Ok(guid)
}

/// Return the GUID of the etkey at `path`, if it exists and is valid.
#[must_use]
pub fn read_etkey_guid(path: &Path) -> Option<String> {
    read_etkey_file(path).ok().and_then(|b| guid_from_etkey(&b))
}

/// Reads an etkey file, refusing files larger than [`ETKEY_MAX_FILE_SIZE`] bytes.
fn read_etkey_file(path: &Path) -> io::Result<Vec<u8>> {
    let file = fs::File::open(path)?;
    let mut bytes = Vec::with_capacity(ETKEY_SIZE);
    file.take(ETKEY_MAX_FILE_SIZE as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > ETKEY_MAX_FILE_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} is larger than {ETKEY_MAX_FILE_SIZE} bytes",
                path.display()
            ),
        ));
    }
    Ok(bytes)
}

fn write_etkey(path: &Path, bytes: &[u8]) -> Result<(), NetError> {
    write_private_file(path, bytes)?;
    Ok(())
}

fn write_and_sync(file: &mut fs::File, bytes: &[u8]) -> io::Result<()> {
    file.write_all(bytes)?;
    file.sync_all()
}

/// Atomically replaces `path` with `bytes`, readable by the owner only (`0600` on Unix).
///
/// The data goes to a uniquely named temp file next to `path` (created exclusively, so
/// concurrent writers never share one) and is then renamed over `path`. Used for secrets such
/// as `etkey` and `cl-token.dat`.
pub(crate) fn write_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let name = path
        .file_name()
        .map_or_else(|| "secret".to_owned(), |n| n.to_string_lossy().into_owned());
    let mut last_err = None;
    for _ in 0..8 {
        let tmp = parent.join(format!(
            ".{name}.{}.{:016x}.tmp",
            std::process::id(),
            random_u64()
        ));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = match options.open(&tmp) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                last_err = Some(err);
                continue;
            }
            Err(err) => return Err(err),
        };
        let written = write_and_sync(&mut file, bytes);
        drop(file);
        let result = written.and_then(|()| fs::rename(&tmp, path));
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        return result;
    }
    Err(last_err.unwrap_or_else(|| {
        io::Error::new(io::ErrorKind::AlreadyExists, "no free temporary file name")
    }))
}

/// Register `cl_guid` as a `USERINFO | ROM | PROTECTED` cvar holding `guid` (`Cvar_Get` +
/// `Cvar_Set` in `CL_Init`). Any user/config-provided value is overridden.
pub fn register_cl_guid(cvars: &mut CvarRegistry, guid: &str) -> Result<(), CvarError> {
    cvars.register(
        CL_GUID_CVAR,
        guid,
        CvarFlags::USERINFO | CvarFlags::ROM | CvarFlags::PROTECTED,
    )?;
    if cvars.get_str(CL_GUID_CVAR) != Some(guid) {
        cvars.force_set(CL_GUID_CVAR, guid)?;
    }
    Ok(())
}

/// Load/generate the etkey under `home_path` and register the derived `cl_guid`. Returns the GUID.
pub fn ensure_cl_guid(cvars: &mut CvarRegistry, home_path: &Path) -> Result<String, NetError> {
    let guid = load_guid(home_path)?;
    register_cl_guid(cvars, &guid)?;
    Ok(guid)
}

/// `<home_path>/silent/silent.dat`.
#[must_use]
pub fn silent_dat_path(home_path: &Path) -> PathBuf {
    home_path.join("silent").join(SILENT_DAT_FILE)
}

/// `<home_path>/nitmod/nitmod.dat`.
#[must_use]
pub fn nitmod_dat_path(home_path: &Path) -> PathBuf {
    home_path.join("nitmod").join(NITMOD_DAT_FILE)
}

/// Derive a 32-char uppercase hex GUID from raw persistent identity bytes (`silent.dat` /
/// `nitmod.dat`), using a domain-separated seed.
#[must_use]
pub fn guid_from_mod_secret(domain_seed: u32, secret: &[u8]) -> Option<String> {
    if secret.len() < 16 {
        return None;
    }
    let first = md5_seed_hex(domain_seed, secret);
    Some(md5_seed_hex(GUID_SEED_2, first.as_bytes()).to_ascii_uppercase())
}

/// Derive a deterministic 40-char uppercase hex identifier for ETPro (`etpro_guid`) from an
/// `etkey`, used for profile identification on `b_anticheat 0` servers.
#[must_use]
pub fn derive_etpro_guid(etkey: &[u8]) -> Option<String> {
    let base = guid_from_etkey(etkey)?;
    let tail = md5_seed_hex(0x0045_5450, base.as_bytes()).to_ascii_uppercase();
    Some(format!("{base}{}", &tail[..8]))
}

fn load_or_generate_mod_guid(path: &Path, domain_seed: u32) -> Result<String, NetError> {
    let bytes = match read_etkey_file(path) {
        Ok(existing) if existing.len() >= 16 => existing,
        Ok(_) => {
            let fresh = format!("{}{:016X}", generate_etkey(), random_u64());
            write_private_file(path, fresh.as_bytes())?;
            fresh.into_bytes()
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let fresh = format!("{}{:016X}", generate_etkey(), random_u64());
            write_private_file(path, fresh.as_bytes())?;
            fresh.into_bytes()
        }
        Err(err) => return Err(err.into()),
    };
    Ok(guid_from_mod_secret(domain_seed, &bytes).unwrap_or_else(|| UNKNOWN_GUID.to_owned()))
}

/// Load or generate silEnT's persistent `silent.dat` secret under `home_path` and return its
/// 32-char uppercase `sil_guid`.
pub fn load_or_generate_silent_guid(home_path: &Path) -> Result<String, NetError> {
    load_or_generate_mod_guid(&silent_dat_path(home_path), 0x0053_494C)
}

/// Load or generate N!tmod's persistent `nitmod.dat` secret under `home_path` and return its
/// 32-char uppercase `n_guid`.
pub fn load_or_generate_nitmod_guid(home_path: &Path) -> Result<String, NetError> {
    load_or_generate_mod_guid(&nitmod_dat_path(home_path), 0x004E_4954)
}

/// Register a mod-specific GUID cvar (`sil_guid`, `n_guid`, `etpro_guid`) as
/// `USERINFO | ROM | PROTECTED`.
pub fn register_mod_guid(
    cvars: &mut CvarRegistry,
    cvar_name: &str,
    guid: &str,
) -> Result<(), CvarError> {
    cvars.register(
        cvar_name,
        guid,
        CvarFlags::USERINFO | CvarFlags::ROM | CvarFlags::PROTECTED,
    )?;
    if cvars.get_str(cvar_name) != Some(guid) {
        cvars.force_set(cvar_name, guid)?;
    }
    Ok(())
}

/// Every mod-specific GUID userinfo cvar managed by [`sync_mod_guid_cvars`].
pub const MOD_GUID_CVARS: [&str; 3] = [SIL_GUID_CVAR, N_GUID_CVAR, ETPRO_GUID_CVAR];

/// Exposes at most one mod GUID in userinfo: `active` (the connected server's
/// `ModCapabilities::custom_guid_cvar`). Every other mod GUID cvar is removed so its value is
/// never sent to a server running a different mod, where an admin could replay it to
/// impersonate the player. The persistent secret behind `active` (`silent.dat` / `nitmod.dat`)
/// is only created on first use, so players who never join that mod get no file.
///
/// Returns the registered GUID, or `None` when `active` is `None` or not a known mod GUID cvar.
pub fn sync_mod_guid_cvars(
    cvars: &mut CvarRegistry,
    home_path: &Path,
    active: Option<&str>,
) -> Result<Option<String>, NetError> {
    let active = active.and_then(|a| {
        MOD_GUID_CVARS
            .into_iter()
            .find(|name| name.eq_ignore_ascii_case(a))
    });
    for name in MOD_GUID_CVARS {
        if Some(name) != active && cvars.get(name).is_some() {
            let _ = cvars.remove(name);
        }
    }
    let Some(active) = active else {
        return Ok(None);
    };
    let guid = match active {
        SIL_GUID_CVAR => load_or_generate_silent_guid(home_path)?,
        N_GUID_CVAR => load_or_generate_nitmod_guid(home_path)?,
        _ => {
            let key = read_etkey_file(&etkey_path(home_path))?;
            derive_etpro_guid(&key)
                .ok_or(NetError::InvalidState("etkey too short for etpro_guid"))?
        }
    };
    register_mod_guid(cvars, active, &guid)?;
    Ok(Some(guid))
}

/// Build the connect/`userinfo` string from all `USERINFO` cvars (`Cvar_InfoString(CVAR_USERINFO)`),
/// falling back to `defaults` for keys the registry does not define.
#[must_use]
pub fn userinfo_from_cvars(cvars: &CvarRegistry, defaults: &InfoString) -> InfoString {
    let mut info = defaults.clone();
    let from_cvars = cvars.userinfo_string();
    for (key, value) in from_cvars.iter() {
        let _ = info.set(key, value);
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "etgold_etkey_{label}_{}_{:x}",
            std::process::id(),
            crate::entropy::random_u64()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn guid_matches_etlegacy_golden_values() {
        // Golden values produced by ET:Legacy `Com_MD5FileETCompat` (qcommon/md5.c @ 9a1318e).
        let cases = [
            (
                "0000001002201101011230451234",
                "101C78A2CF5FAAFA3B38855362F6F579",
            ),
            (
                "0000001002202611251230459999",
                "6E6BDDB8A188B7BB4A607B9C3A530F01",
            ),
            (
                "0000001002200001010000000000",
                "9F4105D3F4CD05CF4379184B10067B3F",
            ),
        ];
        for (key, guid) in cases {
            assert_eq!(guid_from_etkey(key.as_bytes()).as_deref(), Some(guid));
        }
        assert_eq!(guid_from_etkey(b"0000001002short"), None);
    }

    #[test]
    fn generated_key_has_etlegacy_format() {
        let key = generate_etkey();
        assert_eq!(key.len(), ETKEY_SIZE);
        assert!(key.starts_with(ETKEY_PREFIX));
        assert!(key.bytes().all(|b| b.is_ascii_digit()));
        assert_eq!(
            format_etkey(2011, 1, 1, 12, 30, 45, 1234),
            "0000001002201101011230451234"
        );
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_782), (2026, 11, 25));
    }

    #[test]
    fn guid_survives_restart_and_fresh_installs_differ() {
        let home_a = temp_home("a");
        let home_b = temp_home("b");

        let guid_a = load_guid(&home_a).unwrap();
        assert_eq!(guid_a.len(), 32);
        assert_eq!(fs::read(etkey_path(&home_a)).unwrap().len(), ETKEY_SIZE);
        // "Restart": same homepath, same GUID.
        assert_eq!(load_guid(&home_a).unwrap(), guid_a);

        // Independent installs get different keys (random suffix + regenerated timestamp).
        let mut guid_b = load_guid(&home_b).unwrap();
        let mut attempts = 0;
        while guid_b == guid_a && attempts < 5 {
            // 1-in-10000 suffix collision within the same second: regenerate.
            fs::remove_file(etkey_path(&home_b)).unwrap();
            guid_b = load_guid(&home_b).unwrap();
            attempts += 1;
        }
        assert_ne!(guid_a, guid_b);

        let _ = fs::remove_dir_all(&home_a);
        let _ = fs::remove_dir_all(&home_b);
    }

    #[test]
    fn short_key_yields_unknown_guid() {
        let home = temp_home("short");
        fs::create_dir_all(home.join(ETKEY_GAME_DIR)).unwrap();
        fs::write(etkey_path(&home), b"0000001002").unwrap();
        assert_eq!(load_guid(&home).unwrap(), UNKNOWN_GUID);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn import_copies_existing_key_and_keeps_identity() {
        let legacy_home = temp_home("legacy");
        let etgold_home = temp_home("etgold");
        let key = b"0000001002201101011230451234";
        fs::create_dir_all(legacy_home.join(ETKEY_GAME_DIR)).unwrap();
        fs::write(etkey_path(&legacy_home), key).unwrap();

        let guid = import_etkey(&etkey_path(&legacy_home), &etgold_home, false).unwrap();
        assert_eq!(guid, "101C78A2CF5FAAFA3B38855362F6F579");
        assert_eq!(load_guid(&etgold_home).unwrap(), guid);

        // Refuses to clobber a different existing key unless asked to.
        fs::write(etkey_path(&etgold_home), b"0000001002200001010000000000").unwrap();
        assert!(import_etkey(&etkey_path(&legacy_home), &etgold_home, false).is_err());
        assert!(import_etkey(&etkey_path(&legacy_home), &etgold_home, true).is_ok());

        let _ = fs::remove_dir_all(&legacy_home);
        let _ = fs::remove_dir_all(&etgold_home);
    }

    #[test]
    fn import_rejects_oversized_source() {
        let src_home = temp_home("bigsrc");
        let home = temp_home("bigdst");
        let src = src_home.join("etkey");
        let mut big = b"0000001002201101011230451234".to_vec();
        big.resize(ETKEY_MAX_FILE_SIZE + 1, b'0');
        fs::write(&src, &big).unwrap();
        assert!(import_etkey(&src, &home, true).is_err());
        assert!(!etkey_path(&home).exists());
        assert_eq!(read_etkey_guid(&src), None);
        let _ = fs::remove_dir_all(&src_home);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn etkey_is_written_atomically_and_privately() {
        let home = temp_home("private");
        load_guid(&home).unwrap();
        let path = etkey_path(&home);
        // No temp files are left behind next to the key.
        let leftovers: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Overwriting a world-readable file also tightens it.
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            write_private_file(&path, b"0000001002201101011230451234").unwrap();
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn cl_guid_is_rom_userinfo_and_feeds_connect_userinfo() {
        let mut cvars = CvarRegistry::new();
        // A stale value from etconfig.cfg must not win over the derived GUID.
        let _ = cvars.set("cl_guid", "E7601D00000000000000000000000001");
        cvars
            .register("name", "^3Gold", CvarFlags::USERINFO | CvarFlags::ARCHIVE)
            .unwrap();
        register_cl_guid(&mut cvars, "101C78A2CF5FAAFA3B38855362F6F579").unwrap();

        let cvar = cvars.get("cl_guid").unwrap();
        assert!(
            cvar.flags()
                .contains(CvarFlags::USERINFO | CvarFlags::ROM | CvarFlags::PROTECTED)
        );
        assert_eq!(cvar.value(), "101C78A2CF5FAAFA3B38855362F6F579");
        // ROM + PROTECTED: user and server-safe writes are rejected.
        let _ = cvars.set("cl_guid", "DEADBEEF");
        assert!(cvars.set_safe("cl_guid", "DEADBEEF").is_err());
        assert_eq!(
            cvars.get_str("cl_guid"),
            Some("101C78A2CF5FAAFA3B38855362F6F579")
        );

        let mut defaults = InfoString::new();
        defaults.set("name", "ETGoldPlayer").unwrap();
        defaults.set("rate", "25000").unwrap();
        let info = userinfo_from_cvars(&cvars, &defaults);
        assert_eq!(
            info.get("cl_guid"),
            Some("101C78A2CF5FAAFA3B38855362F6F579")
        );
        assert_eq!(info.get("name"), Some("^3Gold"));
        assert_eq!(info.get("rate"), Some("25000"));
    }

    #[test]
    fn silent_nitmod_and_etpro_guids_persist_and_register_safely() {
        let home = temp_home("mod_guids");
        let sil1 = load_or_generate_silent_guid(&home).unwrap();
        let sil2 = load_or_generate_silent_guid(&home).unwrap();
        assert_eq!(sil1.len(), 32);
        assert_eq!(sil1, sil2);
        assert!(sil1.bytes().all(|b| b.is_ascii_hexdigit()));

        let nit1 = load_or_generate_nitmod_guid(&home).unwrap();
        let nit2 = load_or_generate_nitmod_guid(&home).unwrap();
        assert_eq!(nit1.len(), 32);
        assert_eq!(nit1, nit2);
        assert_ne!(sil1, nit1);

        let etpro = derive_etpro_guid(b"0000001002201101011230451234").unwrap();
        assert_eq!(etpro.len(), 40);
        assert!(etpro.starts_with("101C78A2CF5FAAFA3B38855362F6F579"));

        let mut cvars = CvarRegistry::new();
        register_mod_guid(&mut cvars, SIL_GUID_CVAR, &sil1).unwrap();
        register_mod_guid(&mut cvars, N_GUID_CVAR, &nit1).unwrap();
        register_mod_guid(&mut cvars, ETPRO_GUID_CVAR, &etpro).unwrap();
        assert_eq!(cvars.get_str(SIL_GUID_CVAR), Some(sil1.as_str()));
        assert_eq!(cvars.get_str(N_GUID_CVAR), Some(nit1.as_str()));
        assert_eq!(cvars.get_str(ETPRO_GUID_CVAR), Some(etpro.as_str()));
        assert!(cvars.set_safe(SIL_GUID_CVAR, "SPOOFED").is_err());

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn sync_mod_guid_cvars_exposes_only_the_active_mod_guid() {
        let home = temp_home("mod_guid_sync");
        let mut cvars = CvarRegistry::new();
        let defaults = InfoString::new();

        // Not on a GUID mod: nothing registered and no mod secret files created.
        assert_eq!(sync_mod_guid_cvars(&mut cvars, &home, None).unwrap(), None);
        assert!(!silent_dat_path(&home).exists());
        assert!(!nitmod_dat_path(&home).exists());

        // silEnT server: only `sil_guid` is in userinfo, and only `silent.dat` exists.
        let sil = sync_mod_guid_cvars(&mut cvars, &home, Some(SIL_GUID_CVAR))
            .unwrap()
            .unwrap();
        let info = userinfo_from_cvars(&cvars, &defaults);
        assert_eq!(info.get(SIL_GUID_CVAR), Some(sil.as_str()));
        assert_eq!(info.get(N_GUID_CVAR), None);
        assert_eq!(info.get(ETPRO_GUID_CVAR), None);
        assert!(silent_dat_path(&home).exists());
        assert!(!nitmod_dat_path(&home).exists());

        // N!tmod server: `sil_guid` is withdrawn, `n_guid` takes its place.
        sync_mod_guid_cvars(&mut cvars, &home, Some(N_GUID_CVAR)).unwrap();
        let info = userinfo_from_cvars(&cvars, &defaults);
        assert_eq!(info.get(SIL_GUID_CVAR), None);
        assert!(info.get(N_GUID_CVAR).is_some());

        // Leaving the mod server removes every mod GUID.
        sync_mod_guid_cvars(&mut cvars, &home, None).unwrap();
        let info = userinfo_from_cvars(&cvars, &defaults);
        assert!(MOD_GUID_CVARS.iter().all(|n| info.get(n).is_none()));

        let _ = fs::remove_dir_all(&home);
    }
}

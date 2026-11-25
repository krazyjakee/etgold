//! `CS_SYSTEMINFO` application (`CL_SystemInfoChanged` in ET:Legacy `src/client/cl_parse.c`)
//! and the client-generated userinfo keys `cg_uinfo` (`CG_setClientFlags`, `cgame/cg_main.c`)
//! and `etVersion` (`cl_cvars.c`), `etlegacy/etlegacy@9a1318e`.
//!
//! The server's systeminfo may only set cvars flagged `SYSTEMINFO`, `SERVER_CREATED` or
//! `USER_CREATED` (plus the engine allowlist `g_synchronousClients`, `pmove_fixed`,
//! `pmove_msec`); unknown keys become `SERVER_CREATED | ROM` cvars and `PROTECTED` cvars are
//! never touched. `sv_cheats 0` locks every `CHEAT` cvar back to its default.

use etgold_cvar::{CvarError, CvarFlags, CvarRegistry, InfoString};

/// `CS_SYSTEMINFO` configstring index.
pub const CS_SYSTEMINFO: u16 = 1;
/// ET:Legacy `CS_SVCVAR` configstring index (`sv_cvar` restrictions).
pub const CS_SVCVAR: u16 = 41;
/// Engine cvars a server may set even though they are not `SYSTEMINFO` cvars.
pub const SERVER_SETTABLE_CVARS: [&str; 3] = ["g_synchronousClients", "pmove_fixed", "pmove_msec"];
/// `DEFAULT_SV_FPS`.
pub const DEFAULT_SV_FPS: i32 = 20;

/// `etVersion` userinfo value. Servers parse it with `Com_ParseUA`, so it must start with the
/// ET:Legacy product label for the client to be treated as authentication aware.
pub const ET_VERSION: &str = "ET Legacy v2.83.2 linux-x86_64";

/// Client flag bits in `cg_uinfo` (`CGF_*`, `bg_public.h`).
pub const CGF_AUTORELOAD: i32 = 0x01;
/// `CGF_STATSDUMP`.
pub const CGF_STATSDUMP: i32 = 0x02;
/// `CGF_AUTOACTIVATE`.
pub const CGF_AUTOACTIVATE: i32 = 0x04;
/// `CGF_PREDICTITEMS`.
pub const CGF_PREDICTITEMS: i32 = 0x08;
/// `CGF_ACTIVATELEAN`.
pub const CGF_ACTIVATELEAN: i32 = 0x10;
/// `cg_autoAction` bit: dump stats at intermission (`AA_STATSDUMP`).
pub const AA_STATSDUMP: i32 = 0x04;

/// Result of applying a systeminfo string.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemInfoChange {
    /// `sv_serverid`.
    pub server_id: i32,
    /// `sv_fps` (`DEFAULT_SV_FPS` when absent).
    pub sv_fps: i32,
    /// `sv_cheats != 0` (`cl_connectedToCheatServer`).
    pub cheats: bool,
    /// `sv_pure != 0` (`cl_connectedToPureServer`).
    pub pure: bool,
    /// Validated server `fs_game`; empty for the base game (`FS_ConditionalRestart` target).
    pub fs_game: String,
    /// `pmove_fixed` sent by the server.
    pub pmove_fixed: Option<bool>,
    /// `pmove_msec` sent by the server (clamped `8..=33`).
    pub pmove_msec: Option<i32>,
    /// `g_synchronousClients` sent by the server.
    pub synchronous_clients: Option<bool>,
    /// Cvars written.
    pub applied: Vec<String>,
    /// Keys the server was not allowed to set (or invalid `fs_game` values).
    pub rejected: Vec<String>,
}

/// C `atoi` on an info value (`0` when absent).
fn info_i32(info: &InfoString, key: &str) -> i32 {
    let s = info.get(key).unwrap_or_default().trim_start();
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let mut v: i64 = 0;
    for b in digits.bytes().take_while(u8::is_ascii_digit) {
        v = (v * 10 + i64::from(b - b'0')).min(i64::from(i32::MAX));
    }
    (if neg { -v } else { v }) as i32
}

/// `FS_InvalidGameDir`: `.`/`..` or a path with separators, hardened against anything else
/// that could escape or alias the homepath when the value is used as a directory name: drive /
/// stream separators (`:`), embedded `..`, NUL and other control bytes, and whitespace.
/// The empty string (base game) is valid.
#[must_use]
pub fn invalid_game_dir(dir: &str) -> bool {
    dir == "."
        || dir == ".."
        || dir.contains("..")
        || dir.contains(['/', '\\', ':'])
        || dir.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// `CL_SystemInfoChanged`: applies `system_info` (`CS_SYSTEMINFO`) to `cvars`.
pub fn apply_system_info(cvars: &mut CvarRegistry, system_info: &str) -> SystemInfoChange {
    let info = InfoString::parse(system_info);
    let sv_fps = info_i32(&info, "sv_fps");
    let mut change = SystemInfoChange {
        server_id: info_i32(&info, "sv_serverid"),
        // Zero or negative rates would break snapshot timing: fall back to the default.
        sv_fps: if sv_fps <= 0 { DEFAULT_SV_FPS } else { sv_fps },
        cheats: info_i32(&info, "sv_cheats") != 0,
        pure: info_i32(&info, "sv_pure") != 0,
        ..SystemInfoChange::default()
    };
    // `Cvar_SetCheatState` (and `cl_connectedToCheatServer` unlocking CHEAT cvars).
    cvars.set_cheats_enabled(change.cheats);

    for (key, value) in info.iter() {
        if key.eq_ignore_ascii_case("fs_game") {
            if invalid_game_dir(value) {
                tracing::warn!(value, "server sent invalid fs_game value");
                change.rejected.push(key.to_owned());
                continue;
            }
            value.clone_into(&mut change.fs_game);
        }
        let result: Result<(), CvarError> = match cvars.get(key).map(|c| c.flags()) {
            None => cvars
                .register(key, value, CvarFlags::SERVER_CREATED | CvarFlags::ROM)
                .map(|_| ()),
            Some(flags) => {
                let settable =
                    CvarFlags::SYSTEMINFO | CvarFlags::SERVER_CREATED | CvarFlags::USER_CREATED;
                if flags.intersects(settable)
                    || SERVER_SETTABLE_CVARS
                        .iter()
                        .any(|k| k.eq_ignore_ascii_case(key))
                {
                    cvars.set_safe(key, value).map(|_| ())
                } else {
                    Err(CvarError::ServerNotAllowed(key.to_owned()))
                }
            }
        };
        match result {
            Ok(()) => change.applied.push(key.to_owned()),
            Err(err) => {
                tracing::debug!(%err, key, value, "server is not allowed to set cvar");
                change.rejected.push(key.to_owned());
            }
        }
    }

    if info.get("pmove_fixed").is_some() {
        change.pmove_fixed = Some(info_i32(&info, "pmove_fixed") != 0);
    }
    if info.get("pmove_msec").is_some() {
        change.pmove_msec = Some(info_i32(&info, "pmove_msec").clamp(8, 33));
    }
    if info.get("g_synchronousClients").is_some() {
        change.synchronous_clients = Some(info_i32(&info, "g_synchronousClients") != 0);
    }
    change
}

/// `CG_setClientFlags`: `cg_uinfo` = `"<client flags> <cl_timeNudge> <cl_maxpackets>"`.
#[must_use]
pub fn client_uinfo(cvars: &CvarRegistry) -> String {
    let int = |name: &str, default: i32| cvars.get_i32(name).unwrap_or(default);
    let mut flags = 0;
    if int("cg_autoReload", 1) > 0 {
        flags |= CGF_AUTORELOAD;
    }
    if int("cg_autoAction", 0) & AA_STATSDUMP != 0 {
        flags |= CGF_STATSDUMP;
    }
    if int("cg_autoactivate", 1) > 0 {
        flags |= CGF_AUTOACTIVATE;
    }
    if int("cg_predictItems", 1) > 0 {
        flags |= CGF_PREDICTITEMS;
    }
    if int("cg_activateLean", 0) > 0 {
        flags |= CGF_ACTIVATELEAN;
    }
    format!(
        "{flags} {} {}",
        int("cl_timeNudge", 0),
        int("cl_maxpackets", 125)
    )
}

/// Registers `etVersion` and `cg_uinfo` (`USERINFO | ROM`) and refreshes `cg_uinfo` from the
/// current cvars. Returns `true` when `cg_uinfo` changed (a `userinfo` update is due).
pub fn sync_userinfo_cvars(cvars: &mut CvarRegistry) -> bool {
    let rom_info = CvarFlags::USERINFO | CvarFlags::ROM;
    if !cvars.contains("etVersion") {
        let _ = cvars.register("etVersion", ET_VERSION, rom_info);
    }
    if !cvars.contains("cg_uinfo") {
        let _ = cvars.register("cg_uinfo", "0", rom_info);
    }
    let uinfo = client_uinfo(cvars);
    if cvars.get_str("cg_uinfo") == Some(uinfo.as_str()) {
        return false;
    }
    cvars.force_set("cg_uinfo", &uinfo).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{UA_COMPAT_AUTH, UserAgent};

    fn client_cvars() -> CvarRegistry {
        let mut cvars = CvarRegistry::new();
        cvars
            .register("r_wireframe", "0", CvarFlags::CHEAT)
            .unwrap();
        cvars
            .register("cl_maxpackets", "125", CvarFlags::ARCHIVE)
            .unwrap();
        cvars
            .register(
                "auth_server",
                "x",
                CvarFlags::PROTECTED | CvarFlags::SYSTEMINFO,
            )
            .unwrap();
        cvars
            .register("sv_pure", "0", CvarFlags::SYSTEMINFO)
            .unwrap();
        cvars
            .register("pmove_fixed", "0", CvarFlags::empty())
            .unwrap();
        cvars
    }

    #[test]
    fn systeminfo_locks_cheats_and_applies_only_allowed_cvars() {
        let mut cvars = client_cvars();
        cvars.set_cheats_enabled(true);
        cvars.set("r_wireframe", "1").unwrap();

        let change = apply_system_info(
            &mut cvars,
            r"\sv_serverid\4242\sv_cheats\0\sv_pure\1\pmove_fixed\1\pmove_msec\8\cl_maxpackets\15\auth_server\evil\fs_game\legacy\sv_custom\yes",
        );
        assert_eq!(change.server_id, 4242);
        assert_eq!(change.sv_fps, DEFAULT_SV_FPS);
        assert!(!change.cheats && change.pure);
        assert_eq!(change.pmove_fixed, Some(true));
        assert_eq!(change.pmove_msec, Some(8));
        assert_eq!(change.fs_game, "legacy");

        // sv_cheats 0: CHEAT cvars reset and locked.
        assert_eq!(cvars.get_str("r_wireframe"), Some("0"));
        assert!(cvars.set("r_wireframe", "1").is_err());
        // Allowlisted engine cvar and SYSTEMINFO cvar.
        assert_eq!(cvars.get_str("pmove_fixed"), Some("1"));
        assert_eq!(cvars.get_str("sv_pure"), Some("1"));
        // Unknown key: SERVER_CREATED | ROM.
        let custom = cvars.get("sv_custom").unwrap();
        assert!(
            custom
                .flags()
                .contains(CvarFlags::SERVER_CREATED | CvarFlags::ROM)
        );
        // Not allowed: plain user cvar and PROTECTED cvar.
        assert_eq!(cvars.get_str("cl_maxpackets"), Some("125"));
        assert_eq!(cvars.get_str("auth_server"), Some("x"));
        assert!(change.rejected.iter().any(|k| k == "cl_maxpackets"));
        assert!(change.rejected.iter().any(|k| k == "auth_server"));

        // sv_cheats 1 unlocks them again.
        let change = apply_system_info(&mut cvars, r"\sv_cheats\1\sv_fps\40");
        assert!(change.cheats);
        assert_eq!(change.sv_fps, 40);
        assert!(cvars.set("r_wireframe", "1").is_ok());
    }

    #[test]
    fn invalid_fs_game_is_rejected() {
        let mut cvars = client_cvars();
        let change = apply_system_info(&mut cvars, r"\fs_game\..\sv_cheats\0");
        assert_eq!(change.fs_game, "");
        assert!(change.rejected.iter().any(|k| k == "fs_game"));
        assert!(invalid_game_dir("a/b") && invalid_game_dir(".") && !invalid_game_dir("etpro"));
        for bad in [
            "c:", "C:etmain", "a..b", "...", "et\0main", "et main", "tab\t", "\n",
        ] {
            assert!(invalid_game_dir(bad), "{bad:?}");
        }
        for good in ["", "legacy", "n!tmod"] {
            assert!(!invalid_game_dir(good), "{good:?}");
        }
    }

    #[test]
    fn non_positive_sv_fps_falls_back_to_default() {
        let mut cvars = client_cvars();
        assert_eq!(
            apply_system_info(&mut cvars, r"\sv_fps\-20").sv_fps,
            DEFAULT_SV_FPS
        );
        assert_eq!(
            apply_system_info(&mut cvars, r"\sv_fps\0").sv_fps,
            DEFAULT_SV_FPS
        );
    }

    #[test]
    fn cg_uinfo_follows_cvars_and_et_version_is_auth_aware() {
        let mut cvars = CvarRegistry::new();
        assert!(sync_userinfo_cvars(&mut cvars));
        assert_eq!(cvars.get_str("cg_uinfo"), Some("13 0 125"));
        assert!(!sync_userinfo_cvars(&mut cvars), "unchanged");
        let flags = cvars.get("cg_uinfo").unwrap().flags();
        assert!(flags.contains(CvarFlags::USERINFO | CvarFlags::ROM));

        cvars.set("cl_maxpackets", "60").unwrap();
        cvars.set("cl_timeNudge", "-10").unwrap();
        cvars.set("cg_autoAction", "4").unwrap();
        cvars.set("cg_activateLean", "1").unwrap();
        assert!(sync_userinfo_cvars(&mut cvars));
        assert_eq!(cvars.get_str("cg_uinfo"), Some("31 -10 60"));

        let ua = UserAgent::parse(cvars.get_str("etVersion").unwrap());
        assert_eq!(ua.compatible & UA_COMPAT_AUTH, UA_COMPAT_AUTH);
        assert!(cvars.userinfo_string().get("etVersion").is_some());
    }
}

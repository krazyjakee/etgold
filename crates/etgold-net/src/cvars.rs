//! Network client cvars (`client/cl_cvars.c`, `qcommon/net_chan.c`) and their mapping onto
//! [`NetClientConfig`] / [`ServerClockConfig`].

use std::time::Duration;

use etgold_cvar::{CvarError, CvarFlags, CvarRegistry};

use crate::client::NetClientConfig;
use crate::clock::ServerClockConfig;
use crate::entropy::random_u32;
use crate::etkey::userinfo_from_cvars;

/// `cl_timeout` (seconds without a server packet before dropping).
pub const CL_TIMEOUT: &str = "cl_timeout";
/// `cl_activeTimeout` (seconds without a server packet while actively in-game before dropping;
/// `0` falls back to `cl_timeout`).
pub const CL_ACTIVE_TIMEOUT: &str = "cl_activeTimeout";
/// `cl_timeNudge` (ms, clamped to ±30).
pub const CL_TIMENUDGE: &str = "cl_timeNudge";
/// `cl_extrapolationMargin` (ms).
pub const CL_EXTRAPOLATION_MARGIN: &str = "cl_extrapolationMargin";
/// `cl_showTimeDelta` debug print bit field.
pub const CL_SHOWTIMEDELTA: &str = "cl_showTimeDelta";
/// `cl_packetloss` simulated outgoing loss percentage (cheat).
pub const CL_PACKETLOSS: &str = "cl_packetloss";
/// `cl_packetdelay` simulated outgoing delay in ms (cheat).
pub const CL_PACKETDELAY: &str = "cl_packetdelay";
/// `cl_packetdup` redundant usercmd count.
pub const CL_PACKETDUP: &str = "cl_packetdup";
/// `rconPassword`.
pub const RCON_PASSWORD: &str = "rconPassword";
/// `rconAddress` (target for `rcon` while not connected).
pub const RCON_ADDRESS: &str = "rconAddress";
/// `password` (`CVAR_USERINFO`, not archived): sent in the `connect` / `userinfo` string for
/// `g_password` and private slots (`sv_privatePassword`). `et://host/password` targets set it.
pub const PASSWORD: &str = "password";
/// `net_qport` (randomised once per process, `CVAR_INIT`).
pub const NET_QPORT: &str = "net_qport";

/// A random `net_qport` (`Com_RandomBytes(&qport) & 0xffff`).
#[must_use]
pub fn random_qport() -> u16 {
    (random_u32() & 0xffff) as u16
}

/// Register the network cvars with ET:Legacy defaults and flags. `cl_guid` is registered by
/// [`crate::etkey::ensure_cl_guid`].
pub fn register_net_cvars(cvars: &mut CvarRegistry) -> Result<(), CvarError> {
    cvars.register(CL_TIMEOUT, "200", CvarFlags::empty())?;
    cvars.register(CL_ACTIVE_TIMEOUT, "10", CvarFlags::empty())?;
    cvars.register(CL_EXTRAPOLATION_MARGIN, "1", CvarFlags::ARCHIVE)?;
    cvars.register(CL_TIMENUDGE, "0", CvarFlags::TEMP)?;
    cvars.register(CL_SHOWTIMEDELTA, "0", CvarFlags::TEMP)?;
    cvars.register(RCON_PASSWORD, "", CvarFlags::TEMP | CvarFlags::PROTECTED)?;
    cvars.register(RCON_ADDRESS, "", CvarFlags::PROTECTED)?;
    // `cl_cvars.c`: `Cvar_Get("password", "", CVAR_USERINFO)` so `/password x`, cfg files and
    // `+set password x` reach the server, marked `PROTECTED` so servers cannot alter it.
    cvars.register(PASSWORD, "", CvarFlags::USERINFO | CvarFlags::PROTECTED)?;
    cvars.register(CL_PACKETLOSS, "0", CvarFlags::CHEAT)?;
    cvars.register(CL_PACKETDELAY, "0", CvarFlags::CHEAT)?;
    cvars.register(CL_PACKETDUP, "1", CvarFlags::ARCHIVE)?;
    if !cvars.contains(NET_QPORT) {
        cvars.register(NET_QPORT, &random_qport().to_string(), CvarFlags::INIT)?;
    }
    Ok(())
}

/// Clock tunables from cvars (missing cvars keep defaults).
#[must_use]
pub fn clock_config_from_cvars(cvars: &CvarRegistry) -> ServerClockConfig {
    let d = ServerClockConfig::default();
    ServerClockConfig {
        time_nudge: cvars.get_i32(CL_TIMENUDGE).unwrap_or(d.time_nudge),
        extrapolation_margin: cvars
            .get_i32(CL_EXTRAPOLATION_MARGIN)
            .unwrap_or(d.extrapolation_margin),
        show_time_delta: cvars.get_i32(CL_SHOWTIMEDELTA).unwrap_or(d.show_time_delta),
    }
}

impl NetClientConfig {
    /// Build a config whose `userinfo` is every `USERINFO` cvar (including the ROM `cl_guid`),
    /// with the static defaults only filling keys the registry lacks, and whose tunables come from
    /// `cl_timeout`, `cl_packetdup`, `cl_packetloss`, `cl_packetdelay`, `net_qport` and the clock
    /// cvars.
    #[must_use]
    pub fn from_cvars(cvars: &CvarRegistry) -> Self {
        let defaults = Self::default();
        let userinfo = userinfo_from_cvars(cvars, &defaults.userinfo);
        let mut cfg = Self {
            userinfo,
            ..defaults
        };
        cfg.apply_cvars(cvars);
        cfg.sync_punkbuster_from_cvars(cvars);
        if let Some(qport) = cvars
            .get_str(NET_QPORT)
            .and_then(|q| q.trim().parse::<i64>().ok())
        {
            cfg.qport = (qport & 0xffff) as u16;
        }
        cfg
    }

    /// Refresh runtime tunables (not userinfo / qport) from cvars.
    pub fn apply_cvars(&mut self, cvars: &CvarRegistry) {
        if let Some(t) = cvars.get_f32(CL_TIMEOUT)
            && t.is_finite()
            && t > 0.0
        {
            self.timeout = Duration::from_secs_f32(t);
        }
        if let Some(t) = cvars.get_f32(CL_ACTIVE_TIMEOUT)
            && t.is_finite()
        {
            self.active_timeout = if t > 0.0 {
                Duration::from_secs_f32(t)
            } else {
                self.timeout
            };
        }
        if let Some(dup) = cvars.get_i32(CL_PACKETDUP) {
            self.packet_dup = dup.clamp(0, 5) as usize;
        }
        if let Some(loss) = cvars.get_i32(CL_PACKETLOSS) {
            self.packet_loss = loss.clamp(0, 100) as u32;
        }
        if let Some(delay) = cvars.get_i32(CL_PACKETDELAY) {
            self.packet_delay = Duration::from_millis(delay.max(0) as u64);
        }
        self.clock = clock_config_from_cvars(cvars);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_defaults_and_builds_config() {
        let mut cvars = CvarRegistry::new();
        register_net_cvars(&mut cvars).unwrap();
        assert_eq!(cvars.get_i32(CL_TIMEOUT), Some(200));
        assert_eq!(cvars.get_i32(CL_ACTIVE_TIMEOUT), Some(10));
        assert!(
            cvars
                .get(CL_PACKETLOSS)
                .unwrap()
                .flags()
                .contains(CvarFlags::CHEAT)
        );
        for name in [RCON_PASSWORD, RCON_ADDRESS, PASSWORD] {
            assert!(
                cvars
                    .get(name)
                    .unwrap()
                    .flags()
                    .contains(CvarFlags::PROTECTED),
                "{name} must be PROTECTED"
            );
        }

        cvars.set(CL_TIMENUDGE, "-50").unwrap();
        cvars.set(CL_TIMEOUT, "30").unwrap();
        cvars.set(CL_ACTIVE_TIMEOUT, "15").unwrap();
        cvars
            .register("name", "^1Tester", CvarFlags::USERINFO)
            .unwrap();
        crate::etkey::register_cl_guid(&mut cvars, "101C78A2CF5FAAFA3B38855362F6F579").unwrap();

        let cfg = NetClientConfig::from_cvars(&cvars);
        assert_eq!(cfg.timeout, Duration::from_secs(30));
        assert_eq!(cfg.active_timeout, Duration::from_secs(15));

        // `cl_activeTimeout 0` disables the shorter active timeout and falls back to `cl_timeout`.
        cvars.set(CL_ACTIVE_TIMEOUT, "0").unwrap();
        let fallback_cfg = NetClientConfig::from_cvars(&cvars);
        assert_eq!(fallback_cfg.active_timeout, Duration::from_secs(30));
        assert_eq!(cfg.userinfo.get(PASSWORD), Some(""));
        assert_eq!(cfg.clock.time_nudge, -50, "clamped only when applied");
        assert_eq!(cfg.userinfo.get("name"), Some("^1Tester"));
        assert_eq!(
            cfg.userinfo.get("cl_guid"),
            Some("101C78A2CF5FAAFA3B38855362F6F579")
        );
        assert_eq!(
            u32::from(cfg.qport),
            cvars.get_i32(NET_QPORT).unwrap() as u32 & 0xffff
        );
    }

    #[test]
    fn password_is_a_userinfo_cvar_that_is_not_archived() {
        let mut cvars = CvarRegistry::new();
        // `set password x` before the engine registers it (cfg / `+set`) keeps the value.
        cvars.set(PASSWORD, "early").unwrap();
        register_net_cvars(&mut cvars).unwrap();
        let flags = cvars.get(PASSWORD).unwrap().flags();
        assert!(flags.contains(CvarFlags::USERINFO | CvarFlags::PROTECTED));
        assert!(!flags.contains(CvarFlags::ARCHIVE));
        assert_eq!(cvars.get_str(PASSWORD), Some("early"));

        cvars.set(PASSWORD, "scrim123").unwrap();
        let cfg = NetClientConfig::from_cvars(&cvars);
        assert_eq!(cfg.userinfo.get(PASSWORD), Some("scrim123"));
        assert!(
            cfg.userinfo
                .to_wire_string()
                .contains(r"\password\scrim123")
        );
    }
}

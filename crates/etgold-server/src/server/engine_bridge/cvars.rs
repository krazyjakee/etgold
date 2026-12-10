use std::time::Duration;

use etgold_cvar::{BigInfoString, CvarFlags, CvarRegistry, InfoString};
use etgold_net::{
    CS_SYSTEMINFO, ETGOLD_PROFILE_KEY, EtGoldServerMode, PROTOCOL_VERSION, SV_ETGOLD_MAPS_KEY,
    SV_FOG_DIST_KEY, SV_MIN_VIEW_DIST_KEY, set_etgold_server_info,
};
use etgold_quicdl::SYSTEMINFO_KEY as QUICDL_SYSTEMINFO_KEY;

use super::ServerState;
use crate::anticheat::DEFAULT_DEMO_BUFFER_MAX_BYTES;
use crate::bots::omnibot_compat::BotEngine;
use crate::config::{
    NATIVE_MAX_GENTITIES, ServerConfig, check_mixed_map_rotation, normalize_server_fog_dist,
    normalize_server_view_dist, validate_etgold_required_message,
};
use crate::fingerprint::PRIVACY_DISCLOSURE_NOTICE;
use crate::game_abi::{GameEngineBridge, game_import};
use crate::server::io_helpers::server_version_string;
use crate::timing::{NATIVE_PMOVE_MSEC, NATIVE_SV_FPS};
use crate::xpsave::DEFAULT_XPSAVE_EXPIRY_SECS;

impl ServerState {
    pub(in crate::server) fn build_serverinfo(&self) -> InfoString {
        let mut info = InfoString::new();
        let _ = info.set("sv_hostname", &self.config.hostname);
        let _ = info.set("mapname", &self.world.map_name);
        let _ = info.set("protocol", &PROTOCOL_VERSION.to_string());
        let _ = info.set("sv_maxclients", &self.effective_max_clients().to_string());
        let _ = info.set("g_gametype", &self.config.gametype.to_string());
        let _ = info.set("gamename", &self.config.fs_game);
        let _ = info.set("version", &server_version_string());
        let _ = info.set("sv_pure", if self.config.sv_pure { "1" } else { "0" });
        let _ = info.set(
            "sv_punkbuster",
            if self.config.sv_punkbuster { "1" } else { "0" },
        );
        let _ = info.set(
            "sv_allowDownload",
            if self.config.sv_allow_download {
                "1"
            } else {
                "0"
            },
        );
        let _ = info.set(
            "g_needpass",
            if self.config.g_password.is_empty() {
                "0"
            } else {
                "1"
            },
        );
        if self.config.advertise_etgold_info {
            let _ = set_etgold_server_info(&mut info, self.mode, self.config.etgold_min_version);
        }
        // Append all live `CVAR_SERVERINFO` cvars (including mod-registered cvars like `P`,
        // `g_antilag`, `g_friendlyFire`, `timelimit`, `mod_version`, `omnibot_playing`),
        // preserving canonical casing while keeping dynamic core keys authoritative.
        for cvar in self.cvars.iter() {
            if !cvar
                .flags()
                .intersects(CvarFlags::SERVERINFO | CvarFlags::SERVERINFO_NOUPDATE)
            {
                continue;
            }
            // When Omni-Bot owns a Classic map, omit ETGold's inactive native bot cvars from
            // `CS_SERVERINFO` so server browsers stay clean.
            if !self.native_bots_enabled()
                && (cvar.name().eq_ignore_ascii_case("bot_enable")
                    || cvar.name().eq_ignore_ascii_case("bot_minplayers")
                    || cvar.name().eq_ignore_ascii_case("bot_difficulty"))
            {
                continue;
            }
            if info.contains_key(cvar.name()) {
                continue;
            }
            // Whenever ETGold's built-in bot runtime owns the active map (Classic or Native),
            // keep `omnibot_playing` synchronized to the live bot count.
            if self.native_bots_enabled() && cvar.name().eq_ignore_ascii_case("omnibot_playing") {
                let _ = info.set(cvar.name(), &self.active_bot_count().to_string());
                continue;
            }
            // Match Quake 3 / ET:Legacy `Info_SetValueForKey`: omit empty values so
            // `CS_SERVERINFO` / `statusResponse` never emits empty `\\` pairs (e.g. `\URL\\`).
            if cvar.value().is_empty() {
                continue;
            }
            let _ = info.set(cvar.name(), cvar.value());
        }
        if self.fingerprint_enabled && !info.contains_key("sv_privacyNotice") {
            let _ = info.set("sv_privacyNotice", PRIVACY_DISCLOSURE_NOTICE);
        }
        info
    }

    pub(in crate::server) fn build_systeminfo(&self) -> BigInfoString {
        let mut info = BigInfoString::new();
        let _ = info.set("sv_serverid", &self.server_id.to_string());
        let sv_fps = if self.mode == EtGoldServerMode::Native {
            NATIVE_SV_FPS
        } else {
            self.config.sv_fps
        };
        let _ = info.set("sv_fps", &sv_fps.to_string());
        let _ = info.set("sv_pure", if self.config.sv_pure { "1" } else { "0" });
        let _ = info.set(
            "sv_punkbuster",
            if self.config.sv_punkbuster { "1" } else { "0" },
        );
        let _ = info.set("fs_game", &self.config.fs_game);
        let _ = info.set("cm_optimizePatchPlanes", "0");
        if self.mode == EtGoldServerMode::Native {
            let _ = info.set(ETGOLD_PROFILE_KEY, "native");
            let _ = info.set("pmove_fixed", "1");
            let _ = info.set("pmove_msec", &NATIVE_PMOVE_MSEC.to_string());
        }
        if self.config.sv_pure && !self.pure_manifest.paks.is_empty() {
            let _ = info.set("sv_paks", &self.pure_manifest.sv_paks_string());
            let _ = info.set("sv_pakNames", &self.pure_manifest.sv_pak_names_string());
        }
        if !self.pure_manifest.referenced_paks.is_empty() {
            let _ = info.set(
                "sv_referencedPaks",
                &self.pure_manifest.sv_referenced_paks_string(),
            );
            let _ = info.set(
                "sv_referencedPakNames",
                &self.pure_manifest.sv_referenced_pak_names_string(),
            );
        }
        if let Some(min_view) = self.config.effective_sv_min_view_dist() {
            let _ = info.set(SV_MIN_VIEW_DIST_KEY, &min_view.to_string());
        }
        if let Some(fog_dist) = self.config.effective_sv_fog_dist() {
            let _ = info.set(SV_FOG_DIST_KEY, &fog_dist.to_string());
        }
        if let Some(offer) = self.quicdl_offer.as_deref()
            && self.config.sv_quic_download
            && self.config.sv_allow_download
        {
            let _ = info.set(QUICDL_SYSTEMINFO_KEY, offer);
        }
        if self.config.advertise_etgold_info {
            let advertised = self.discoverable_maps_cache.get_or_refresh(&self.vfs);
            if !advertised.is_empty() {
                let _ = info.set(SV_ETGOLD_MAPS_KEY, &advertised);
            }
        }
        for cvar in self.cvars.iter() {
            if !cvar.flags().contains(CvarFlags::SYSTEMINFO) {
                continue;
            }
            if cvar.name().eq_ignore_ascii_case(SV_MIN_VIEW_DIST_KEY)
                || cvar.name().eq_ignore_ascii_case(SV_FOG_DIST_KEY)
            {
                continue;
            }
            if info.contains_key(cvar.name()) {
                continue;
            }
            // Match Quake 3 / ET:Legacy `Info_SetValueForKey_Big`: omit empty `CS_SYSTEMINFO`
            // values so serialized systeminfo never contains empty `\\` pairs.
            if cvar.value().is_empty() {
                continue;
            }
            let _ = info.set(cvar.name(), cvar.value());
        }
        info
    }

    pub(in crate::server) fn sync_info_configstrings(&mut self) {
        let serverinfo = self.build_serverinfo().to_wire_string();
        let systeminfo = self.build_systeminfo().to_wire_string();
        self.world.set_configstring(0, &serverinfo);
        self.world.set_configstring(CS_SYSTEMINFO, &systeminfo);
        self.invalidate_oob_cache();
    }

    pub(in crate::server) fn sync_and_broadcast_info_configstrings(&mut self, flags: CvarFlags) {
        let to_sync = self.info_broadcast_coalescer.record_or_flush_now(flags);
        self.flush_info_configstrings(to_sync);
    }

    pub(in crate::server) fn flush_info_configstrings(&mut self, flags: CvarFlags) {
        if flags.contains(CvarFlags::SERVERINFO) {
            let serverinfo = self.build_serverinfo().to_wire_string();
            self.set_configstring(0, &serverinfo);
            self.invalidate_oob_cache();
        }
        if flags.contains(CvarFlags::SYSTEMINFO) {
            let systeminfo = self.build_systeminfo().to_wire_string();
            self.set_configstring(CS_SYSTEMINFO, &systeminfo);
        }
    }

    pub(in crate::server) fn sync_config_from_cvar(&mut self, name: &str, value: &str) {
        if sync_server_config_cvar(&mut self.config, name, value) {
            self.master_dirty = true;
        }
        self.invalidate_oob_cache();
        if name.eq_ignore_ascii_case("sv_quicDownload")
            || name.eq_ignore_ascii_case("sv_allowDownload")
        {
            self.sync_and_broadcast_info_configstrings(CvarFlags::SYSTEMINFO);
        }
        if name.eq_ignore_ascii_case("g_password") {
            let needpass = if self.config.g_password.is_empty() {
                "0"
            } else {
                "1"
            };
            let _ = self.cvars.force_set("g_needpass", needpass);
            self.sync_and_broadcast_info_configstrings(CvarFlags::SERVERINFO);
        } else if name.eq_ignore_ascii_case("sv_maxRate") {
            let sv_max_rate = self.config.sv_max_rate;
            for client in self.clients.iter_mut().flatten() {
                client.update_rate_from_userinfo(sv_max_rate);
            }
        } else if name.eq_ignore_ascii_case("sv_etgoldRequiredMessage") {
            let (msg, warn) = validate_etgold_required_message(Some(value));
            if let Some(w) = warn {
                tracing::warn!("{w}");
            }
            if self.cvars.get_str("sv_etgoldRequiredMessage") != Some(msg.as_str()) {
                let _ = self.cvars.force_set("sv_etgoldRequiredMessage", &msg);
            }
            self.effective_etgold_message = msg;
        } else if name.eq_ignore_ascii_case("sv_mapRotation") {
            for map in &mut self.config.map_rotation {
                if self
                    .vfs
                    .exists_discoverable(&format!("maps/{}.egw", map.name))
                {
                    map.is_egw_world = true;
                    map.max_entities = map.max_entities.max(NATIVE_MAX_GENTITIES);
                }
            }
            if let Some(rot_warn) = check_mixed_map_rotation(&self.config.map_rotation) {
                tracing::warn!("{rot_warn}");
            }
        } else if name.eq_ignore_ascii_case("sv_demoRecord")
            || name.eq_ignore_ascii_case("sv_demoMaxMiB")
        {
            self.demo_cvars_dirty = true;
        } else if name.eq_ignore_ascii_case("sv_fingerprintEnabled") {
            self.fingerprint_enabled = value.trim() != "0";
            self.sync_and_broadcast_info_configstrings(CvarFlags::SERVERINFO);
        } else if name.eq_ignore_ascii_case("sv_fingerprintAutoKick") {
            self.fingerprint_auto_kick = value.trim() != "0";
        } else if name.eq_ignore_ascii_case("sv_xpSave") {
            self.xpsave_enabled = value.trim() != "0";
        } else if name.eq_ignore_ascii_case("sv_xpSaveMaxAge") {
            self.xpsave_max_age_secs = value
                .trim()
                .parse::<u64>()
                .unwrap_or(DEFAULT_XPSAVE_EXPIRY_SECS);
            self.xpsave_cvars_dirty = true;
        } else if name.is_char_boundary(4) && name[..4].eq_ignore_ascii_case("bot_") {
            self.bot_cvars_dirty = true;
            if name.eq_ignore_ascii_case("bot_engine") {
                self.bot_engine = BotEngine::parse(value);
                self.sync_and_broadcast_info_configstrings(CvarFlags::SERVERINFO);
            } else if name.eq_ignore_ascii_case("bot_skill") {
                let _ = self.cvars.force_set("bot_difficulty", value);
            } else if name.eq_ignore_ascii_case("bot_difficulty") {
                let _ = self.cvars.force_set("bot_skill", value);
            }
        } else if name.eq_ignore_ascii_case("omnibot_enable")
            || name.eq_ignore_ascii_case("omnibot_path")
        {
            self.bot_cvars_dirty = true;
        }
    }

    pub(in crate::server) fn build_info_response_info(
        &self,
        challenge: Option<&str>,
    ) -> InfoString {
        let mut info = InfoString::new();
        if let Some(ch) = challenge {
            let _ = info.set("challenge", ch);
        }
        let active_clients = self.active_client_count();
        let human_clients = self.human_client_count();
        let bot_clients = self.active_bot_count();
        let public_max_clients = self
            .effective_max_clients()
            .saturating_sub(self.config.sv_private_clients);
        let _ = info.set("version", &server_version_string());
        let _ = info.set("protocol", &PROTOCOL_VERSION.to_string());
        let _ = info.set("hostname", &self.config.hostname);
        let _ = info.set("serverload", "0");
        let _ = info.set("mapname", &self.world.map_name);
        let _ = info.set("clients", &active_clients.to_string());
        // Match ET:Legacy `SVC_Info` (`humans`) so both ET:Legacy and ETGold browsers
        // distinguish human players from bots.
        let _ = info.set("humans", &human_clients.to_string());
        let _ = info.set("bots", &bot_clients.to_string());
        let _ = info.set("sv_maxclients", &public_max_clients.to_string());
        let _ = info.set(
            "sv_privateClients",
            &self.config.sv_private_clients.to_string(),
        );
        let _ = info.set("gametype", &self.config.gametype.to_string());
        let _ = info.set("pure", if self.config.sv_pure { "1" } else { "0" });
        let _ = info.set(
            "punkbuster",
            if self.config.sv_punkbuster { "1" } else { "0" },
        );
        if self.config.sv_min_ping != 0 {
            let _ = info.set("minPing", &self.config.sv_min_ping.to_string());
        }
        if self.config.sv_max_ping != 0 {
            let _ = info.set("maxPing", &self.config.sv_max_ping.to_string());
        }
        let _ = info.set(
            "sv_allowAnonymous",
            if self.config.sv_allow_anonymous {
                "1"
            } else {
                "0"
            },
        );
        if !self.config.fs_game.is_empty() {
            let _ = info.set("game", &self.config.fs_game);
        }
        let friendly_fire = self
            .cvars
            .get_i32("g_friendlyFire")
            .unwrap_or(1)
            .to_string();
        let _ = info.set("friendlyFire", &friendly_fire);
        let maxlives = if self.cvars.get_i32("g_maxlives").unwrap_or(0) != 0 {
            "1"
        } else {
            "0"
        };
        let _ = info.set("maxlives", maxlives);
        let _ = info.set(
            "needpass",
            if self.config.g_password.is_empty() {
                "0"
            } else {
                "1"
            },
        );
        // ET:Legacy clients (`CL_ServerInfoPacketCheck`) refuse to connect unless the
        // `infoResponse` carries `gamename` = GAMENAME_STRING ("et"), as `SVC_Info` sends.
        let _ = info.set("gamename", "et");
        for (cvar_name, info_key) in [
            ("g_antilag", "g_antilag"),
            ("g_heavyWeaponRestriction", "weaprestrict"),
            ("g_balancedteams", "balancedteams"),
            ("g_oss", "oss"),
        ] {
            if let Some(val) = self.cvars.get_str(cvar_name)
                && !val.is_empty()
            {
                let _ = info.set(info_key, val);
            }
        }
        if self.config.advertise_etgold_info {
            let _ = set_etgold_server_info(&mut info, self.mode, self.config.etgold_min_version);
        }
        info
    }
}

/// Synchronize engine-owned [`ServerConfig`] fields when a matching cvar changes.
///
/// Returns `true` if master server configuration (`dedicated` or `sv_master1..5`) changed.
pub(in crate::server) fn sync_server_config_cvar(
    config: &mut ServerConfig,
    name: &str,
    value: &str,
) -> bool {
    let mut master_changed = false;
    if name.eq_ignore_ascii_case("sv_hostname") {
        config.hostname = value.to_owned();
    } else if name.eq_ignore_ascii_case("sv_maxclients") {
        if let Ok(n) = value.trim().parse::<usize>() {
            config.max_clients = n;
        }
    } else if name.eq_ignore_ascii_case("sv_maxClientsPerIp")
        || name.eq_ignore_ascii_case("sv_ipMaxClients")
    {
        if let Ok(n) = value.trim().parse::<usize>() {
            config.sv_max_clients_per_ip = n;
        }
    } else if name.eq_ignore_ascii_case("sv_privateClients") {
        if let Ok(n) = value.trim().parse::<usize>() {
            config.sv_private_clients = n;
        }
    } else if name.eq_ignore_ascii_case("sv_privatePassword") {
        config.sv_private_password = value.to_owned();
    } else if name.eq_ignore_ascii_case("g_password") {
        config.g_password = value.to_owned();
    } else if name.eq_ignore_ascii_case("g_gametype") {
        if let Ok(n) = value.trim().parse::<i32>() {
            config.gametype = n;
        }
    } else if name.eq_ignore_ascii_case("sv_fps") {
        if let Ok(n) = value.trim().parse::<u32>() {
            config.sv_fps = n;
        }
    } else if name.eq_ignore_ascii_case("sv_pure") {
        config.sv_pure = value.trim() != "0";
    } else if name.eq_ignore_ascii_case("sv_punkbuster") {
        config.sv_punkbuster = value.trim() != "0";
    } else if name.eq_ignore_ascii_case("sv_allowDownload") {
        config.sv_allow_download = value.trim() != "0";
    } else if name.eq_ignore_ascii_case("sv_quicDownload") {
        config.sv_quic_download = value.trim() != "0";
    } else if name.eq_ignore_ascii_case("sv_dlRate") {
        if let Ok(rate) = value.trim().parse::<u32>() {
            config.sv_dl_rate = rate;
        }
    } else if name.eq_ignore_ascii_case("sv_wwwDownload") {
        config.sv_www_download = value.trim() != "0";
    } else if name.eq_ignore_ascii_case("sv_wwwBaseURL") {
        config.sv_www_base_url = value.to_owned();
    } else if name.eq_ignore_ascii_case("sv_wwwDlDisconnected") {
        config.sv_www_dl_disconnected = value.trim() != "0";
    } else if name.eq_ignore_ascii_case("sv_wwwFallbackURL") {
        config.sv_www_fallback_url = value.to_owned();
    } else if name.eq_ignore_ascii_case("sv_timeout") {
        if let Ok(secs) = value.trim().parse::<u64>() {
            config.client_timeout = Duration::from_secs(secs);
        }
    } else if name.eq_ignore_ascii_case("sv_zombietime") {
        if let Ok(secs) = value.trim().parse::<u64>() {
            config.zombie_timeout = Duration::from_secs(secs);
        }
    } else if name.eq_ignore_ascii_case("sv_maxRate") {
        if let Ok(rate) = value.trim().parse::<u32>() {
            config.sv_max_rate = rate;
        }
    } else if name.eq_ignore_ascii_case("sv_minPing") {
        if let Ok(p) = value.trim().parse::<i32>() {
            config.sv_min_ping = p;
        }
    } else if name.eq_ignore_ascii_case("sv_maxPing") {
        if let Ok(p) = value.trim().parse::<i32>() {
            config.sv_max_ping = p;
        }
    } else if name.eq_ignore_ascii_case("sv_allowAnonymous") {
        config.sv_allow_anonymous = value.trim() != "0";
    } else if name.eq_ignore_ascii_case("rconPassword") {
        config.rcon_password = value.to_owned();
    } else if name.eq_ignore_ascii_case("dedicated") {
        if let Ok(d) = value.trim().parse::<u8>() {
            config.dedicated = d;
            master_changed = true;
        }
    } else if name.eq_ignore_ascii_case(SV_MIN_VIEW_DIST_KEY) {
        if value.trim().is_empty() {
            config.sv_min_view_dist = 0.0;
        } else if let Ok(dist) = value.trim().parse::<f32>() {
            config.sv_min_view_dist = normalize_server_view_dist(dist);
        }
    } else if name.eq_ignore_ascii_case(SV_FOG_DIST_KEY) {
        if value.trim().is_empty() {
            config.sv_fog_dist = 0.0;
        } else if let Ok(dist) = value.trim().parse::<f32>() {
            config.sv_fog_dist = normalize_server_fog_dist(dist);
        }
    } else if name.eq_ignore_ascii_case("sv_mapRotation") {
        config.map_rotation = value
            .split([' ', ','])
            .filter(|m| !m.is_empty())
            .map(|m| config.descriptor_for_map(m, false, false))
            .collect();
    } else if name.eq_ignore_ascii_case("sv_etgoldRequiredMessage") {
        config.etgold_required_message_override = Some(value.to_owned());
    } else if let Some(slot_str) = name
        .to_ascii_lowercase()
        .strip_prefix("sv_master")
        .map(str::to_owned)
        && let Ok(slot) = slot_str.parse::<usize>()
        && (1..=5).contains(&slot)
    {
        config.set_master_slot(slot, value);
        master_changed = true;
    }
    master_changed
}

pub(in crate::server) fn register_server_cvars(
    cvars: &mut CvarRegistry,
    config: &ServerConfig,
    effective_etgold_msg: &str,
) {
    let _ = cvars.register(
        "sv_hostname",
        &config.hostname,
        CvarFlags::SERVERINFO | CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_maxclients",
        &config.max_clients.to_string(),
        CvarFlags::SERVERINFO | CvarFlags::LATCH,
    );
    let _ = cvars.register(
        "sv_maxClientsPerIp",
        &config.sv_max_clients_per_ip.to_string(),
        CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_privateClients",
        &config.sv_private_clients.to_string(),
        CvarFlags::SERVERINFO,
    );
    let _ = cvars.register(
        "sv_privatePassword",
        &config.sv_private_password,
        CvarFlags::empty(),
    );
    let _ = cvars.register("g_password", &config.g_password, CvarFlags::empty());
    let _ = cvars.register(
        "g_needpass",
        if config.g_password.is_empty() {
            "0"
        } else {
            "1"
        },
        CvarFlags::SERVERINFO,
    );
    let _ = cvars.register(
        "g_gametype",
        &config.gametype.to_string(),
        CvarFlags::SERVERINFO | CvarFlags::LATCH,
    );
    let _ = cvars.register("sv_fps", &config.sv_fps.to_string(), CvarFlags::SYSTEMINFO);
    let _ = cvars.register(
        "sv_pure",
        if config.sv_pure { "1" } else { "0" },
        CvarFlags::SYSTEMINFO | CvarFlags::SERVERINFO,
    );
    let _ = cvars.register(
        "sv_punkbuster",
        if config.sv_punkbuster { "1" } else { "0" },
        CvarFlags::SERVERINFO | CvarFlags::LATCH,
    );
    let _ = cvars.register(
        "sv_allowDownload",
        if config.sv_allow_download { "1" } else { "0" },
        CvarFlags::SERVERINFO | CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_dlRate",
        &config.sv_dl_rate.to_string(),
        CvarFlags::SERVERINFO | CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_quicDownload",
        if config.sv_quic_download { "1" } else { "0" },
        CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_wwwDownload",
        if config.sv_www_download { "1" } else { "0" },
        CvarFlags::ARCHIVE,
    );
    let _ = cvars.register("sv_wwwBaseURL", &config.sv_www_base_url, CvarFlags::ARCHIVE);
    let _ = cvars.register(
        "sv_wwwDlDisconnected",
        if config.sv_www_dl_disconnected {
            "1"
        } else {
            "0"
        },
        CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_wwwFallbackURL",
        &config.sv_www_fallback_url,
        CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_maxRate",
        &config.sv_max_rate.to_string(),
        CvarFlags::SERVERINFO | CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_minPing",
        &config.sv_min_ping.to_string(),
        CvarFlags::SERVERINFO | CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_maxPing",
        &config.sv_max_ping.to_string(),
        CvarFlags::SERVERINFO | CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_allowAnonymous",
        if config.sv_allow_anonymous { "1" } else { "0" },
        CvarFlags::SERVERINFO,
    );
    let _ = cvars.register(
        "sv_timeout",
        &config.client_timeout.as_secs().to_string(),
        CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_zombietime",
        &config.zombie_timeout.as_secs().to_string(),
        CvarFlags::ARCHIVE,
    );
    let _ = cvars.register("rconPassword", &config.rcon_password, CvarFlags::empty());
    let _ = cvars.register(
        "fs_game",
        &config.fs_game,
        CvarFlags::SYSTEMINFO | CvarFlags::INIT,
    );
    let _ = cvars.register(
        "fs_basepath",
        &config.fs_basepath.to_string_lossy(),
        CvarFlags::INIT,
    );
    let _ = cvars.register(
        "fs_homepath",
        &config.fs_homepath.to_string_lossy(),
        CvarFlags::INIT,
    );
    let _ = cvars.register("mapname", "", CvarFlags::SERVERINFO | CvarFlags::ROM);
    let _ = cvars.register("sv_serverid", "1", CvarFlags::SYSTEMINFO | CvarFlags::ROM);
    let _ = cvars.register("sv_cheats", "0", CvarFlags::SYSTEMINFO | CvarFlags::ROM);
    let _ = cvars.register(
        "version",
        &server_version_string(),
        CvarFlags::SERVERINFO | CvarFlags::ROM,
    );
    let _ = cvars.register(
        "protocol",
        &PROTOCOL_VERSION.to_string(),
        CvarFlags::SERVERINFO | CvarFlags::ROM,
    );
    let _ = cvars.register("dedicated", &config.dedicated.to_string(), CvarFlags::INIT);
    let _ = cvars.register(
        "gamename",
        &config.fs_game,
        CvarFlags::SERVERINFO | CvarFlags::ROM,
    );
    let _ = cvars.register(
        "sv_etgoldRequiredMessage",
        effective_etgold_msg,
        CvarFlags::ARCHIVE,
    );
    let _ = cvars.register("sv_demoRecord", "1", CvarFlags::ARCHIVE);
    let _ = cvars.register(
        "sv_demoMaxMiB",
        &(DEFAULT_DEMO_BUFFER_MAX_BYTES / (1024 * 1024)).to_string(),
        CvarFlags::ARCHIVE,
    );
    let _ = cvars.register("sv_fingerprintEnabled", "1", CvarFlags::ARCHIVE);
    let _ = cvars.register("sv_fingerprintAutoKick", "0", CvarFlags::ARCHIVE);
    let _ = cvars.register("sv_xpSave", "1", CvarFlags::ARCHIVE);
    let _ = cvars.register(
        "sv_xpSaveMaxAge",
        &DEFAULT_XPSAVE_EXPIRY_SECS.to_string(),
        CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "bot_engine",
        BotEngine::default().as_str(),
        CvarFlags::ARCHIVE,
    );
    let master_slots = config.effective_master_slots();
    for (idx, slot) in master_slots.iter().enumerate() {
        let name = format!("sv_master{}", idx + 1);
        let val = slot.as_deref().unwrap_or("");
        let _ = cvars.register(&name, val, CvarFlags::ARCHIVE);
    }
    let min_view_str = config
        .effective_sv_min_view_dist()
        .map_or_else(|| "0".to_owned(), |d| d.to_string());
    let _ = cvars.register(SV_MIN_VIEW_DIST_KEY, &min_view_str, CvarFlags::SYSTEMINFO);
    let fog_dist_str = config
        .effective_sv_fog_dist()
        .map_or_else(|| "0".to_owned(), |d| d.to_string());
    let _ = cvars.register(SV_FOG_DIST_KEY, &fog_dist_str, CvarFlags::SYSTEMINFO);
    if !config.map_rotation.is_empty() {
        let joined = config
            .map_rotation
            .iter()
            .map(|m| m.name.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let _ = cvars.register("sv_mapRotation", &joined, CvarFlags::ARCHIVE);
    }
    // ET:Legacy `vm_ext.h` extension discovery sentinel.
    let _ = cvars.register(
        "//trap_GetValue",
        &game_import::TRAP_GETVALUE.to_string(),
        CvarFlags::ROM | CvarFlags::NOTABCOMPLETE,
    );
}

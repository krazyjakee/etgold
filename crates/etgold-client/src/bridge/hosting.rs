//! In-process server lifetime. Construct and drop the entire game on its own thread.
//! The client uses its normal UDP handshake, prediction and loading path over loopback.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, OnceLock, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use etgold_cvar::InfoString;
use etgold_net::{MASTER_SERVER_NAME, PORT_SERVER, TerritoryMode};
use etgold_server::{
    BotDifficulty, DedicatedServer, NATIVE_MAX_CLIENTS, NATIVE_SV_FPS, ServerConfig,
};
use etgold_vfs::VfsConfig;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Access {
    #[default]
    Local,
    Lan,
    Internet,
}

pub(crate) struct HostSettings {
    pub access: Access,
    pub hostname: String,
    pub password: String,
    pub port: u16,
    pub players: usize,
    pub bots: usize,
    pub difficulty: BotDifficulty,
    pub territory: Option<TerritoryMode>,
    pub minutes: u32,
}

impl Default for HostSettings {
    fn default() -> Self {
        Self {
            access: Access::Local,
            hostname: "ETGold Game".into(),
            password: String::new(),
            port: PORT_SERVER,
            players: 16,
            bots: 7,
            difficulty: BotDifficulty::Normal,
            territory: None,
            minutes: 30,
        }
    }
}

impl HostSettings {
    fn config(&self, paths: &VfsConfig) -> Result<ServerConfig, String> {
        let hostname = self.hostname.trim();
        if hostname.is_empty()
            || hostname.len() > 64
            || !InfoString::is_valid_value(hostname)
            || hostname.chars().any(char::is_control)
        {
            return Err(
                "Enter a server name up to 64 bytes without quotes, backslashes or semicolons."
                    .into(),
            );
        }
        let local = self.access == Access::Local;
        let password = if local { "" } else { self.password.as_str() };
        if password.len() > 32
            || !InfoString::is_valid_value(password)
            || !password.bytes().all(|b| b.is_ascii_graphic() && b != b'/')
        {
            return Err("Use up to 32 printable ASCII characters without spaces, quotes, slashes or semicolons for the password.".into());
        }
        let players = self.players.clamp(1, NATIVE_MAX_CLIENTS);
        let bots = self.bots.min(players - 1);
        let mut config = ServerConfig {
            bind_addr: if local {
                (Ipv4Addr::LOCALHOST, 0).into()
            } else {
                (Ipv4Addr::UNSPECIFIED, self.port.max(1)).into()
            },
            dedicated: if self.access == Access::Internet {
                2
            } else {
                1
            },
            hostname: hostname.to_owned(),
            g_password: password.to_owned(),
            fs_basepath: paths.base_path.clone(),
            fs_homepath: paths.home_path.clone(),
            fs_game: paths.fs_game.clone(),
            fs_basegame: paths.fs_basegame.clone(),
            max_clients: players,
            gametype: self.territory.map_or(2, TerritoryMode::gametype_id),
            sv_pure: !local,
            ..ServerConfig::default()
        };
        if self.access == Access::Internet {
            config.set_master_slot(1, MASTER_SERVER_NAME);
        }
        config.set_initial_cvar("bot_enable", if bots > 0 { "1" } else { "0" }, 0);
        config.set_initial_cvar("bot_fill_mode", "fixed", 0);
        config.set_initial_cvar("bot_minplayers", bots.to_string(), 0);
        config.set_initial_cvar("bot_maxbots", bots.to_string(), 0);
        for key in ["bot_skill", "bot_difficulty"] {
            config.set_initial_cvar(key, self.difficulty.as_i32().to_string(), 0);
        }
        config.set_initial_cvar(
            "timelimit",
            self.minutes.min(120).to_string(),
            etgold_cvar::CvarFlags::SERVERINFO.bits(),
        );
        config.set_initial_cvar("g_warmup", "10", 0);
        config.set_initial_cvar("match_minplayers", "1", 0);
        Ok(config)
    }
}

/// Closing the only sender wakes the tick loop, even if the application exits mid-load.
pub(crate) struct HostedGame {
    stop: Option<mpsc::Sender<()>>,
    ready: Arc<OnceLock<SocketAddr>>,
    thread: Option<JoinHandle<Result<(), String>>>,
}

impl HostedGame {
    pub fn start(settings: &HostSettings, paths: &VfsConfig, map: String) -> Result<Self, String> {
        let config = settings.config(paths)?;
        let (tx, rx) = mpsc::channel();
        let ready = Arc::new(OnceLock::new());
        let signal = Arc::clone(&ready);
        let handle = thread::Builder::new()
            .name("etgold-host".into())
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                let territory = TerritoryMode::from_gametype(config.gametype);
                let mut server = DedicatedServer::bind_hosted(config)
                    .map_err(|err| format!("Cannot start server on this computer. {err}"))?;
                let result = run_match(&mut server, &map, territory, &rx, &signal);
                server.shutdown(Instant::now());
                result
            })
            .map_err(|err| err.to_string())?;
        Ok(Self {
            stop: Some(tx),
            ready,
            thread: Some(handle),
        })
    }

    pub fn address(&self) -> Option<SocketAddr> {
        self.ready.get().copied()
    }

    pub fn stop(&mut self) {
        self.stop = None;
    }

    pub fn stopping(&self) -> bool {
        self.stop.is_none()
    }

    pub fn finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub fn join(&mut self) -> Result<(), String> {
        self.stop();
        if let Some(handle) = self.thread.take() {
            handle
                .join()
                .map_err(|_| "The hosted server stopped unexpectedly.".to_owned())??;
        }
        Ok(())
    }
}

impl Drop for HostedGame {
    fn drop(&mut self) {
        if let Err(err) = self.join() {
            tracing::warn!(%err, "hosted server stopped");
        }
    }
}

fn run_match(
    server: &mut DedicatedServer,
    map: &str,
    territory: Option<TerritoryMode>,
    stop: &mpsc::Receiver<()>,
    ready: &OnceLock<SocketAddr>,
) -> Result<(), String> {
    if !matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty)) {
        return Ok(());
    }
    let map_started = Instant::now();
    server
        .load_map_by_name(map)
        .map_err(|err| format!("Cannot load {map}. {err}"))?;
    if territory.is_some() && server.territory_engine().is_none() {
        return Err(format!(
            "{map} has no playable territory regions. Choose a different map."
        ));
    }
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, server.local_addr().port()));
    let _ = ready.set(addr);
    tracing::info!(%map, %addr, map_ms = map_started.elapsed().as_millis(), "hosted server ready");
    let step = Duration::from_millis(1000 / u64::from(NATIVE_SV_FPS));
    let mut deadline = Instant::now();
    // Keep the same fixed step and bounded catch-up as etgold-ded. A cancelled startup
    // never polls the network or announces a newly loaded map.
    while !server.is_shutting_down()
        && matches!(
            stop.recv_timeout(deadline.saturating_duration_since(Instant::now())),
            Err(mpsc::RecvTimeoutError::Timeout)
        )
    {
        server
            .tick(step.as_millis() as i32, Instant::now())
            .map_err(|err| err.to_string())?;
        deadline += step;
        let now = Instant::now();
        if now.saturating_duration_since(deadline) > step * 5 {
            deadline = now;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::UdpSocket;

    use etgold_cvar::{CvarFlags, CvarRegistry};
    use etgold_net::ClientEvent;

    use super::*;
    use crate::bridge::{ClientGameSession, net_loop};

    #[test]
    fn only_internet_hosts_announce_and_bots_leave_a_slot_for_the_host() {
        let paths = VfsConfig::new("base", "home", "legacy").with_base_game("etpro");
        let mut settings = HostSettings {
            players: 4,
            bots: 99,
            password: "private".into(),
            ..Default::default()
        };
        let local = settings.config(&paths).unwrap();
        assert!(local.bind_addr.ip().is_loopback());
        assert_eq!(local.bind_addr.port(), 0);
        assert!(local.g_password.is_empty());
        assert_eq!(local.dedicated, 1);
        assert!(local.sv_masters.iter().all(Option::is_none));
        assert_eq!(local.fs_game, "legacy");
        assert_eq!(local.fs_basegame.as_deref(), Some("etpro"));
        assert!(
            local
                .initial_cvars
                .iter()
                .any(|(key, value, _)| key == "bot_minplayers" && value == "3")
        );

        settings.access = Access::Lan;
        settings.port = 27961;
        let lan = settings.config(&paths).unwrap();
        assert!(lan.bind_addr.ip().is_unspecified());
        assert_eq!(lan.bind_addr.port(), 27961);
        assert_eq!(lan.dedicated, 1);
        assert!(lan.sv_masters.iter().all(Option::is_none));
        assert_eq!(lan.g_password, "private");

        settings.access = Access::Internet;
        let public = settings.config(&paths).unwrap();
        assert_eq!(public.dedicated, 2);
        assert_eq!(public.sv_masters[0].as_deref(), Some(MASTER_SERVER_NAME));
        settings.password = "bad;password".into();
        assert!(settings.config(&paths).is_err());
    }

    #[test]
    fn local_match_loads_then_joins_and_releases_the_socket() {
        let root = std::env::temp_dir().join(format!("etgold-host-{}", std::process::id()));
        let maps = root.join("base/etmain/maps");
        std::fs::create_dir_all(&maps).unwrap();
        std::fs::write(
            maps.join("host_test.egw"),
            r#"
version = 1
name = "host_test"
world_mins = [-512.0, -512.0, -128.0]
world_maxs = [512.0, 512.0, 512.0]
entity_string = '{ "classname" "worldspawn" }'
"#,
        )
        .unwrap();
        let paths = VfsConfig::new(root.join("base"), root.join("home"), "etmain");
        let settings = HostSettings {
            bots: 0,
            ..Default::default()
        };
        let mut game = HostedGame::start(&settings, &paths, "host_test".into()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while game.address().is_none() && !game.finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let addr = game.address().expect("host must finish loading");
        assert!(addr.ip().is_loopback());
        let mut cvars = CvarRegistry::new();
        etgold_net::sync_userinfo_cvars(&mut cvars);
        cvars
            .register("password", "unrelated", CvarFlags::USERINFO)
            .unwrap();
        let mut session = ClientGameSession::default();
        net_loop::connect_hosted(&mut session, &cvars, addr, "", 0.0).unwrap();
        assert!(session.link.hosted);
        assert_eq!(cvars.get_str("password"), Some("unrelated"));
        let net = session.net.as_mut().unwrap();
        assert_eq!(net.config().userinfo.get("password"), Some(""));
        let mut joined = false;
        while !joined && Instant::now() < deadline {
            for event in net.poll().unwrap() {
                if let ClientEvent::Gamestate(gs) = event {
                    assert_eq!(gs.map_name().as_deref(), Some("host_test"));
                    joined = true;
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        net_loop::disconnect(&mut session);
        assert!(!session.link.hosted);
        assert!(session.net.is_none());
        game.join().unwrap();
        let _socket = UdpSocket::bind(addr).expect("host port was released");
        std::fs::remove_dir_all(root).unwrap();
        assert!(joined);
    }
}

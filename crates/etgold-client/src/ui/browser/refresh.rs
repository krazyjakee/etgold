//! Master-list refresh / saved-server ping triggers and browser console commands.

use super::*;

/// Returns `true` when entering [`UiScreen::ServerBrowser`] should automatically request a
/// fresh master server list (Internet tab and either empty or older than
/// [`SERVER_LIST_STALE_AFTER`]).
#[must_use]
pub fn should_auto_refresh_master_list(
    source: BrowserSource,
    servers_empty: bool,
    elapsed_since_refresh: Option<Duration>,
) -> bool {
    if source != BrowserSource::Internet {
        return false;
    }
    servers_empty || elapsed_since_refresh.is_some_and(|d| d >= SERVER_LIST_STALE_AFTER)
}

/// Returns `true` when `browser.servers` holds no Internet (`Global`) rows (ignoring `Lan` and
/// `Manual` favourite/recent rows).
#[must_use]
pub fn internet_servers_empty(browser: &ServerBrowserState, extras: &BrowserExtras) -> bool {
    !browser.servers.iter().any(|s| {
        !matches!(
            extras.row_sources.get(&s.address),
            Some(ServerSource::Lan | ServerSource::Manual)
        )
    })
}

/// Returns `true` when `browser.servers` holds no LAN rows.
#[must_use]
pub(super) fn lan_servers_empty(browser: &ServerBrowserState, extras: &BrowserExtras) -> bool {
    !browser
        .servers
        .iter()
        .any(|s| extras.row_sources.get(&s.address) == Some(&ServerSource::Lan))
}

/// Saved addresses for `Favourites` / `Recent` that are not currently cached in `browser.servers`.
pub(super) fn uncached_saved_addresses(
    source: BrowserSource,
    browser: &ServerBrowserState,
    extras: &BrowserExtras,
) -> Vec<SocketAddr> {
    let candidates: Vec<SocketAddr> = match source {
        BrowserSource::Favourites => browser.favorites.iter().copied().collect(),
        BrowserSource::Recent => extras.recent.iter().map(|(a, _)| *a).collect(),
        BrowserSource::Internet | BrowserSource::Lan => return Vec::new(),
    };
    candidates
        .into_iter()
        .filter(|addr| !browser.servers.iter().any(|s| s.address == *addr))
        .collect()
}

/// `OnEnter(UiScreen::ServerBrowser)`: automatically triggers a master server list refresh when
/// the Internet server list is empty or stale so clicking `PLAY` never opens an empty browser
///.
pub fn auto_refresh_server_browser_on_enter_system(
    mut browser: ResMut<ServerBrowserState>,
    extras: Res<BrowserExtras>,
    mut actions: MessageWriter<ServerBrowserActionEvent>,
) {
    if should_auto_refresh_master_list(
        extras.source,
        internet_servers_empty(&browser, &extras),
        extras.last_refresh.map(|at| at.elapsed()),
    ) {
        browser.status_message = "Querying Protocol 84 master servers...".to_owned();
        actions.write(ServerBrowserActionEvent::RefreshMasterList);
    }
}

/// `OnEnter(UiScreen::ServerBrowser)`: triggers a LAN scan when entering on the Local tab with
/// no LAN rows, or pings uncached Favourites / Recent servers so they populate live info promptly.
pub fn auto_ping_saved_servers_on_enter_system(
    mut browser: ResMut<ServerBrowserState>,
    extras: Res<BrowserExtras>,
    mut actions: MessageWriter<ServerBrowserActionEvent>,
    mut pings: MessageWriter<BrowserPingRequest>,
) {
    match extras.source {
        BrowserSource::Internet => {}
        BrowserSource::Lan => {
            if lan_servers_empty(&browser, &extras) {
                browser.status_message = "Searching the local network...".to_owned();
                actions.write(ServerBrowserActionEvent::RefreshLan);
            }
        }
        BrowserSource::Favourites | BrowserSource::Recent => {
            let missing = uncached_saved_addresses(extras.source, &browser, &extras);
            if !missing.is_empty() {
                pings.write(BrowserPingRequest {
                    addresses: missing,
                    with_status: false,
                });
            }
        }
    }
}

pub(super) fn cmd_dispatch_browser(
    ctx: &mut crate::cmd::CmdContext<'_>,
    args: &etgold_cvar::CmdArgs,
) {
    ctx.dispatched.push(args.clone());
}

pub(super) fn register_browser_commands_system(
    registry: Option<ResMut<crate::cmd::CommandRegistry>>,
) {
    if let Some(mut registry) = registry
        && !registry.contains("playonline")
    {
        registry.add(
            "playonline",
            "Opens the Play Online server browser.",
            cmd_dispatch_browser,
        );
    }
}

pub(super) fn trigger_source_refresh(
    source: BrowserSource,
    browser: &mut ServerBrowserState,
    extras: &BrowserExtras,
    actions: &mut MessageWriter<ServerBrowserActionEvent>,
    pings: &mut MessageWriter<BrowserPingRequest>,
) {
    match source {
        BrowserSource::Internet => {
            browser.status_message = "Querying Protocol 84 master servers...".to_owned();
            actions.write(ServerBrowserActionEvent::RefreshMasterList);
        }
        BrowserSource::Lan => {
            browser.status_message = "Searching the local network...".to_owned();
            actions.write(ServerBrowserActionEvent::RefreshLan);
        }
        BrowserSource::Favourites => {
            browser.status_message = "Pinging favourites...".to_owned();
            pings.write(BrowserPingRequest {
                addresses: browser.favorites.iter().copied().collect(),
                with_status: false,
            });
        }
        BrowserSource::Recent => {
            browser.status_message = "Pinging recent servers...".to_owned();
            pings.write(BrowserPingRequest {
                addresses: extras.recent.iter().map(|(a, _)| *a).collect(),
                with_status: false,
            });
        }
    }
}

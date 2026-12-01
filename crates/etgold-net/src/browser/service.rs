//! [`BrowserService`]: the browser state machine on real UDP sockets.

use std::net::SocketAddr;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Instant;

use tracing::{debug, trace};

use super::{BrowserConfig, BrowserEvent, ServerBrowser, resolve_master};
use crate::error::NetError;
use crate::transport::{UdpTransport, UdpTransportConfig};

type Resolved = (Vec<SocketAddr>, Option<SocketAddr>);

/// [`ServerBrowser`] driven by real non-blocking IPv4/IPv6 UDP sockets (`net_enabled`), with
/// master DNS resolution on a background thread. Call [`BrowserService::poll`] once per frame.
#[derive(Debug)]
pub struct BrowserService {
    browser: ServerBrowser,
    v4: Option<UdpTransport>,
    v6: Option<UdpTransport>,
    resolving: Option<Receiver<Resolved>>,
    recv_buf: Vec<u8>,
}

impl BrowserService {
    /// Bind an ephemeral socket for each enabled family (IPv4 with `SO_BROADCAST`, IPv6 with
    /// `IPV6_V6ONLY`). A family whose bind fails is disabled (IPv6 is commonly unavailable);
    /// fails only if no socket could be bound.
    pub fn new(mut config: BrowserConfig) -> Result<Self, NetError> {
        let mut last_err = None;
        let v4 = if config.ipv4 {
            match UdpTransport::bind(
                SocketAddr::from(([0, 0, 0, 0], 0)),
                UdpTransportConfig::default(),
            ) {
                Ok(t) => {
                    let _ = t.as_std().set_broadcast(true);
                    Some(t)
                }
                Err(err) => {
                    last_err = Some(err);
                    None
                }
            }
        } else {
            None
        };
        let v6 = if config.ipv6 {
            match UdpTransport::bind(
                SocketAddr::from(([0u16; 8], 0)),
                UdpTransportConfig {
                    only_v6: Some(true),
                    ..UdpTransportConfig::default()
                },
            ) {
                Ok(t) => Some(t),
                Err(err) => {
                    debug!(%err, "IPv6 browser socket unavailable");
                    last_err = Some(err);
                    None
                }
            }
        } else {
            None
        };
        if v4.is_none() && v6.is_none() {
            return Err(last_err.unwrap_or_else(|| {
                NetError::Command("net_enabled disables both IPv4 and IPv6".to_owned())
            }));
        }
        config.ipv4 = v4.is_some();
        config.ipv6 = v6.is_some();
        Ok(Self {
            browser: ServerBrowser::new(config),
            v4,
            v6,
            resolving: None,
            recv_buf: vec![0u8; 16 * 1024],
        })
    }

    /// Borrow the browser state (rows, config).
    #[must_use]
    pub fn browser(&self) -> &ServerBrowser {
        &self.browser
    }

    /// Mutable browser access (manual rows, config tweaks).
    pub fn browser_mut(&mut self) -> &mut ServerBrowser {
        &mut self.browser
    }

    /// Replaces the browser configuration (e.g. re-read from the cvars before a refresh). An
    /// address family whose socket was not bound stays disabled (`net_enabled` is latched).
    pub fn set_config(&mut self, mut config: BrowserConfig) {
        config.ipv4 &= self.v4.is_some();
        config.ipv6 &= self.v6.is_some();
        *self.browser.config_mut() = config;
    }

    /// `true` while master DNS resolution or any browser query is outstanding.
    #[must_use]
    pub fn is_refreshing(&self) -> bool {
        self.resolving.is_some() || self.browser.is_refreshing()
    }

    /// Resolve the configured masters in the background, then query them on a later
    /// [`BrowserService::poll`]. Ignored while a resolution is already running.
    pub fn refresh_global(&mut self) {
        if self.resolving.is_some() {
            trace!("master resolution already in progress");
            return;
        }
        let cfg = self.browser.config().clone();
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("etgold-master-resolve".to_owned())
            .spawn(move || {
                let mut masters = Vec::new();
                for m in &cfg.masters {
                    match resolve_master(m, cfg.ipv4, cfg.ipv6) {
                        Ok(addrs) => masters.extend(addrs),
                        Err(err) => debug!(master = %m, %err, "master unresolvable"),
                    }
                }
                let block = cfg.block_list_master.as_deref().and_then(|m| {
                    resolve_master(m, cfg.ipv4, cfg.ipv6)
                        .ok()
                        .and_then(|a| a.into_iter().next())
                });
                let _ = tx.send((masters, block));
            });
        match spawned {
            Ok(_) => self.resolving = Some(rx),
            Err(err) => debug!(%err, "failed to spawn master resolver"),
        }
    }

    /// Start LAN discovery.
    pub fn refresh_lan(&mut self, now: Instant) {
        self.browser.refresh_lan(now);
        self.flush();
    }

    /// Request a `getstatus` player list.
    pub fn request_status(&mut self, addr: SocketAddr, now: Instant) {
        self.browser.request_status(addr, now);
        self.flush();
    }

    /// Receive pending datagrams, advance timeouts, send queued pings and return new events.
    pub fn poll(&mut self, now: Instant) -> Vec<BrowserEvent> {
        match self.resolving.as_ref().map(Receiver::try_recv) {
            Some(Ok((masters, block))) => {
                self.resolving = None;
                self.browser.refresh_global(&masters, block, now);
            }
            Some(Err(TryRecvError::Disconnected)) => self.resolving = None,
            Some(Err(TryRecvError::Empty)) | None => {}
        }

        for sock in [self.v4.as_ref(), self.v6.as_ref()].into_iter().flatten() {
            // Bounded drain so a flood cannot stall the frame.
            for _ in 0..1024 {
                match sock.try_recv_from(&mut self.recv_buf) {
                    Ok(Some((n, from))) => {
                        self.browser.handle_packet(from, &self.recv_buf[..n], now);
                    }
                    Ok(None) => break,
                    Err(err) => {
                        // e.g. ICMP port unreachable surfaced as ECONNRESET on Windows.
                        trace!(%err, "browser recv error");
                        break;
                    }
                }
            }
        }

        self.browser.poll(now);
        self.flush();
        self.browser.take_events()
    }

    fn flush(&mut self) {
        for d in self.browser.take_outgoing() {
            let sock = if d.to.is_ipv4() {
                self.v4.as_ref()
            } else {
                self.v6.as_ref()
            };
            if let Some(sock) = sock
                && let Err(err) = sock.send_to(&d.payload, d.to)
            {
                trace!(to = %d.to, %err, "browser send failed");
            }
        }
    }
}

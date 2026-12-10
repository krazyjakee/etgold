//! Community mod & PunkBuster client UI overlays (#241, #244, #245, #246, #250):
//!
//! - silEnT / N!tmod intermission map-vote `bevy_egui` panel (`CGameState::map_vote` ->
//!   `mapvote <index>` reliable server command).
//! - Fail-closed 32-bit native bridge trust-consent modal (`NativeBridgeConsentState`) showing
//!   the candidate module path, detected [`BinaryArch`], and SHA-256 digest before spawning
//!   `etgold-bridge32`.
//! - Local user-supplied `<home|base>/pb/` PunkBuster client library status (`ClientPbStatus`).

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_bridge32::sha256_file_hex;
use etgold_cgame::{BinaryArch, NativeBridgeTrustPolicy, TrustDecision, inspect_binary_arch};

use crate::bridge::ClientGameSession;
use crate::cmd::ForwardToServerCommand;
use crate::i18n::{tr, tr_fmt, tr_n};
use crate::ui::state::{CvarStore, UiScreen};
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_compact_titlebar, et_ingame_frame,
    et_primary_button,
};

/// Pending interactive consent request before spawning `etgold-bridge32` with a third-party
/// native module binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingBridgeConsent {
    /// Target mod name (`"etpro"`, `"jaymod"`, `"silent"`, `"nitmod"`, `"punkbuster"`).
    pub mod_name: String,
    /// Remote server address requesting the module.
    pub server_address: String,
    /// On-disk path of the module binary.
    pub module_path: PathBuf,
    /// Detected CPU architecture from ELF/PE header inspection.
    pub arch: BinaryArch,
    /// Lowercase 64-char hex SHA-256 digest of the module binary.
    pub sha256_hex: String,
}

/// Resource managing fail-closed consent and pinned SHA-256 trust for the out-of-process 32-bit
/// native module bridge (#241, #250).
#[derive(Resource, Debug, Clone)]
pub struct NativeBridgeConsentState {
    /// Active policy (defaults to [`NativeBridgeTrustPolicy::PromptUser`] for interactive UI,
    /// failing closed unless explicitly approved or pinned).
    pub policy: NativeBridgeTrustPolicy,
    /// Currently displayed consent request modal, if any.
    pub pending: Option<PendingBridgeConsent>,
    /// Lowercase SHA-256 digests approved for this session.
    pub session_approved: BTreeSet<String>,
    /// Lowercase SHA-256 digests persistently pinned by the user.
    pub pinned_hashes: BTreeSet<String>,
    /// Last decision summary for diagnostics/tests.
    pub last_decision: Option<TrustDecision>,
}

impl Default for NativeBridgeConsentState {
    fn default() -> Self {
        Self {
            policy: NativeBridgeTrustPolicy::PromptUser,
            pending: None,
            session_approved: BTreeSet::new(),
            pinned_hashes: BTreeSet::new(),
            last_decision: None,
        }
    }
}

impl NativeBridgeConsentState {
    /// Inspect `module_path` (computing its SHA-256 and [`BinaryArch`]) and evaluate trust.
    /// If user confirmation is required, populates [`Self::pending`] so the consent modal appears.
    pub fn request_module_execution(
        &mut self,
        mod_name: impl Into<String>,
        server_address: impl Into<String>,
        module_path: &Path,
    ) -> TrustDecision {
        let Ok(sha256_hex) = sha256_file_hex(module_path) else {
            self.last_decision = Some(TrustDecision::Denied);
            return TrustDecision::Denied;
        };
        let arch = inspect_file_arch(module_path);
        let already_approved =
            self.session_approved.contains(&sha256_hex) || self.pinned_hashes.contains(&sha256_hex);

        let decision = match &self.policy {
            NativeBridgeTrustPolicy::AllowPinnedHashes { allowed_sha256 } => {
                if allowed_sha256.contains(&sha256_hex) || self.pinned_hashes.contains(&sha256_hex)
                {
                    TrustDecision::Allowed
                } else {
                    TrustDecision::Denied
                }
            }
            other => other.authorize(&sha256_hex, already_approved),
        };

        if decision == TrustDecision::NeedsUserConsent {
            self.pending = Some(PendingBridgeConsent {
                mod_name: mod_name.into(),
                server_address: server_address.into(),
                module_path: module_path.to_path_buf(),
                arch,
                sha256_hex,
            });
        }
        self.last_decision = Some(decision);
        decision
    }

    /// Approve the pending consent request (optionally pinning its SHA-256 across future prompts).
    pub fn approve_pending(&mut self, pin_hash: bool) -> Option<PendingBridgeConsent> {
        let req = self.pending.take()?;
        self.session_approved.insert(req.sha256_hex.clone());
        if pin_hash {
            self.pinned_hashes.insert(req.sha256_hex.clone());
        }
        self.last_decision = Some(TrustDecision::Allowed);
        Some(req)
    }

    /// Deny and clear the pending consent request.
    pub fn deny_pending(&mut self) -> Option<PendingBridgeConsent> {
        let req = self.pending.take()?;
        self.last_decision = Some(TrustDecision::Denied);
        Some(req)
    }
}

/// Effective PunkBuster client cvar configuration synced from [`CvarStore`] (#246).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientPbConfig {
    /// True when either `cl_punkbuster` or `pb_cl_enable` is non-zero.
    pub enabled: bool,
    /// `pb_system` memory-scan mode (`0` or `1`, default `1`).
    pub system_mode: i32,
    /// `pb_sleep` poll sleep interval in ms (`20..=500`, default `500`).
    pub sleep_ms: i32,
    /// `pb_security` override (`0` or `1`, default `0`).
    pub security: i32,
    /// `pb_lan` LAN mode (`0` or `1`, default `0`).
    pub lan_mode: bool,
}

impl Default for ClientPbConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            system_mode: 1,
            sleep_ms: 500,
            security: 0,
            lan_mode: false,
        }
    }
}

/// Discovered user-supplied local PunkBuster client library (`<home|base>/pb/pbcl.*`) and active
/// PunkBuster client cvar configuration (#246, #250).
#[derive(Resource, Debug, Clone, Default, PartialEq, Eq)]
pub struct ClientPbStatus {
    /// Path to discovered `pbcl.so` / `pbcl.dll` library, if installed by the user.
    pub pbcl_path: Option<PathBuf>,
    /// Detected architecture of `pbcl`, if present.
    pub pbcl_arch: Option<BinaryArch>,
    /// Effective PunkBuster client cvar settings (`cl_punkbuster`, `pb_*`).
    pub config: ClientPbConfig,
}

impl ClientPbStatus {
    /// Scan candidate `<root>/pb` directories for user-supplied `pbcl` binaries.
    #[must_use]
    pub fn scan(search_roots: &[&Path]) -> Self {
        let names = ["pbcl.so", "pbcl.dll", "pbclnew.so", "pbclnew.dll"];
        for root in search_roots {
            let pb_dir = root.join("pb");
            if !pb_dir.is_dir() {
                continue;
            }
            for name in names {
                let cand = pb_dir.join(name);
                if cand.is_file() {
                    return Self {
                        pbcl_arch: Some(inspect_file_arch(&cand)),
                        pbcl_path: Some(cand),
                        config: ClientPbConfig::default(),
                    };
                }
            }
        }
        Self::default()
    }

    /// Refresh [`Self::config`] from the live client [`etgold_cvar::CvarRegistry`].
    pub fn refresh_from_cvars(&mut self, reg: &etgold_cvar::CvarRegistry) {
        let cl_pb = reg.get_bool("cl_punkbuster").unwrap_or(false);
        let pb_enable = reg.get_bool("pb_cl_enable").unwrap_or(false);
        self.config = ClientPbConfig {
            enabled: cl_pb || pb_enable,
            system_mode: reg.get_i32("pb_system").unwrap_or(1).clamp(0, 1),
            sleep_ms: reg.get_i32("pb_sleep").unwrap_or(500).clamp(20, 500),
            security: reg.get_i32("pb_security").unwrap_or(0).clamp(0, 1),
            lan_mode: reg.get_bool("pb_lan").unwrap_or(false),
        };
    }

    /// Returns a concise human-readable status summary for the Server Browser / Settings UI.
    #[must_use]
    pub fn summary_line(&self) -> String {
        let state_label = if self.config.enabled {
            format!("enabled, sleep={}ms", self.config.sleep_ms)
        } else {
            "disabled".to_owned()
        };
        match (&self.pbcl_path, self.pbcl_arch) {
            (Some(path), Some(arch)) => {
                format!(
                    "Local PB detected: {} ({}, {state_label})",
                    path.file_name()
                        .map_or_else(|| "pbcl".to_owned(), |n| n.to_string_lossy().into_owned()),
                    arch.as_str()
                )
            }
            _ => format!(
                "No local pb/pbcl binary installed ({state_label}; place user-supplied PB files in <home>/pb)"
            ),
        }
    }
}

fn inspect_file_arch(path: &Path) -> BinaryArch {
    let Ok(mut f) = File::open(path) else {
        return BinaryArch::Unknown;
    };
    let mut header = vec![0u8; 4096];
    let Ok(n) = f.read(&mut header) else {
        return BinaryArch::Unknown;
    };
    inspect_binary_arch(&header[..n])
}

/// Plugin registering silEnT/N!tmod intermission map voting, bridge trust-consent modal, and
/// client PB binary status resources.
pub struct ModCompatUiPlugin;

impl Plugin for ModCompatUiPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<NativeBridgeConsentState>()
            .init_resource::<ClientPbStatus>()
            .add_systems(Update, sync_client_pb_cvars_system)
            .add_systems(
                EguiPrimaryContextPass,
                (
                    render_mod_map_vote_overlay_system,
                    render_bridge_consent_modal_system,
                )
                    .run_if(crate::ui::any_egui_overlay_visible),
            );
    }
}

/// Keeps [`ClientPbStatus::config`] synced with `cl_punkbuster` and `pb_*` cvars.
fn sync_client_pb_cvars_system(
    cvars: Option<Res<CvarStore>>,
    mut pb_status: ResMut<ClientPbStatus>,
    mut last_gen: Local<Option<u64>>,
) {
    let Some(cvars) = cvars else {
        return;
    };
    let generation = cvars.0.generation();
    if *last_gen == Some(generation) {
        return;
    }
    *last_gen = Some(generation);
    pb_status.refresh_from_cvars(&cvars.0);
}

/// Whether the silEnT / N!tmod map-vote window is shown: an open vote with candidates, during
/// intermission, on a server whose mod has map voting. The cursor is freed while it is shown.
#[must_use]
pub fn map_vote_overlay_visible(session: &ClientGameSession) -> bool {
    let map_vote = &session.cgame.state.map_vote;
    map_vote.active
        && !map_vote.candidates.is_empty()
        && session
            .cgame
            .game_profile()
            .capabilities()
            .supports_map_voting
        && session.in_intermission()
}

/// Render the silEnT / N!tmod intermission map-vote overlay (see [`map_vote_overlay_visible`]).
fn render_mod_map_vote_overlay_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    mut session: Option<ResMut<ClientGameSession>>,
    mut server_cmds: MessageWriter<ForwardToServerCommand>,
) {
    if *screen.get() != UiScreen::InGame {
        return;
    }
    let Some(ref mut session) = session else {
        return;
    };
    if !map_vote_overlay_visible(session) {
        return;
    }
    let map_vote = &mut session.cgame.state.map_vote;
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    let mut chosen: Option<usize> = None;
    let mut close = false;
    egui::Window::new("mod_intermission_map_vote")
        .title_bar(false)
        .resizable(false)
        .collapsible(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .max_width(340.0)
        .frame(et_ingame_frame())
        .show(ctx, |ui| {
            et_compact_titlebar(ui, &tr("MAP VOTE"), |_| {});
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(tr("Select the next map:"))
                    .size(11.5)
                    .color(egui_colors::TEXT_MUTED),
            );
            ui.add_space(6.0);
            for cand in &map_vote.candidates {
                let selected = map_vote.local_vote == Some(cand.index);
                let votes_text = tr_n("%s vote", "%s votes", cand.votes as usize);
                let label = format!("{}  ({votes_text})", cand.display_name);
                let resp = if selected {
                    et_primary_button(ui, &label, egui::vec2(316.0, 26.0))
                } else {
                    et_button(ui, &label, egui::vec2(316.0, 26.0))
                };
                if resp.clicked() {
                    chosen = Some(cand.index);
                }
                ui.add_space(3.0);
            }
            ui.add_space(4.0);
            if et_cancel_button(ui, &tr("CLOSE"), egui::vec2(316.0, 24.0)).clicked() {
                close = true;
            }
        });

    if let Some(idx) = chosen {
        map_vote.local_vote = Some(idx);
        server_cmds.write(ForwardToServerCommand(format!("mapvote {idx}")));
    }
    if close {
        // Hides the window until the server sends a new list; votes already cast stand.
        map_vote.active = false;
    }
}

/// Render the fail-closed consent dialog whenever a server/mod requires spawning `etgold-bridge32`.
fn render_bridge_consent_modal_system(
    mut contexts: EguiContexts,
    mut consent: ResMut<NativeBridgeConsentState>,
) {
    let Some(req) = consent.pending.clone() else {
        return;
    };
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    let mut action: Option<Option<bool>> = None;
    egui::Window::new("native_bridge_consent_modal")
        .title_bar(false)
        .resizable(false)
        .collapsible(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .max_width(460.0)
        .frame(et_ingame_frame())
        .show(ctx, |ui| {
            et_compact_titlebar(ui, &tr("NATIVE 32-BIT MODULE CONSENT"), |_| {});
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(tr_fmt(
                    "Server '%s' requests running a native '%s' module in a separate \
                     etgold-bridge32 process. It runs with your account's permissions and can \
                     read and write your files, so only allow modules you trust:",
                    &[req.server_address.as_str(), req.mod_name.as_str()],
                ))
                .size(11.5)
                .color(egui_colors::ET_TEXT_HOVER),
            );
            ui.add_space(6.0);
            let path_display = req.module_path.display().to_string();
            ui.monospace(tr_fmt("Path: %s", &[path_display.as_str()]));
            ui.monospace(tr_fmt("Arch: %s", &[req.arch.as_str()]));
            ui.monospace(format!("SHA-256: {}", req.sha256_hex));
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if et_primary_button(ui, &tr("ALLOW ONCE"), egui::vec2(120.0, 28.0)).clicked() {
                    action = Some(Some(false));
                }
                if et_button(ui, &tr("TRUST SHA-256"), egui::vec2(140.0, 28.0)).clicked() {
                    action = Some(Some(true));
                }
                if et_cancel_button(ui, &tr("DENY"), egui::vec2(100.0, 28.0)).clicked() {
                    action = Some(None);
                }
            });
        });

    match action {
        Some(Some(pin)) => {
            consent.approve_pending(pin);
        }
        Some(None) => {
            consent.deny_pending();
        }
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_consent_state_prompts_approves_pins_and_denies_safely() {
        let dir =
            std::env::temp_dir().join(format!("etgold_client_consent_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("cgame.mp.i386.so");
        let mut elf32 = vec![0u8; 32];
        elf32[0..4].copy_from_slice(b"\x7fELF");
        elf32[4] = 1;
        elf32[5] = 1;
        elf32[18..20].copy_from_slice(&3u16.to_le_bytes());
        std::fs::write(&bin, &elf32).unwrap();

        let mut state = NativeBridgeConsentState::default();
        assert_eq!(
            state.request_module_execution("etpro", "192.0.2.1:27960", &bin),
            TrustDecision::NeedsUserConsent
        );
        let pending = state.pending.as_ref().expect("pending consent modal");
        assert_eq!(pending.arch, BinaryArch::X86_32);
        assert_eq!(pending.sha256_hex.len(), 64);

        // Deny clears pending and records Denied.
        state.deny_pending();
        assert!(state.pending.is_none());
        assert_eq!(state.last_decision, Some(TrustDecision::Denied));

        // Request again and approve with SHA-256 pinning.
        assert_eq!(
            state.request_module_execution("etpro", "192.0.2.1:27960", &bin),
            TrustDecision::NeedsUserConsent
        );
        state.approve_pending(true);
        assert_eq!(
            state.request_module_execution("etpro", "192.0.2.1:27960", &bin),
            TrustDecision::Allowed
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn client_pb_status_discovers_user_supplied_pbcl_in_temp_dir() {
        let dir =
            std::env::temp_dir().join(format!("etgold_client_pb_scan_{}", std::process::id()));
        let pb_dir = dir.join("pb");
        std::fs::create_dir_all(&pb_dir).unwrap();
        let mut elf32 = vec![0u8; 20];
        elf32[0..4].copy_from_slice(b"\x7fELF");
        elf32[4] = 1;
        elf32[5] = 1;
        elf32[18..20].copy_from_slice(&3u16.to_le_bytes());
        std::fs::write(pb_dir.join("pbcl.so"), &elf32).unwrap();

        let status = ClientPbStatus::scan(&[dir.as_path()]);
        assert_eq!(status.pbcl_arch, Some(BinaryArch::X86_32));
        assert!(status.summary_line().contains("pbcl.so"));
        assert!(status.summary_line().contains("x86 (32-bit)"));

        let mut empty = ClientPbStatus::default();
        assert!(empty.summary_line().contains("No local pb/pbcl"));

        let mut reg = etgold_cvar::CvarRegistry::new();
        let _ = reg.register("cl_punkbuster", "0", etgold_cvar::CvarFlags::ARCHIVE);
        let _ = reg.register("pb_cl_enable", "1", etgold_cvar::CvarFlags::ARCHIVE);
        let _ = reg.register("pb_system", "0", etgold_cvar::CvarFlags::ARCHIVE);
        let _ = reg.register("pb_sleep", "120", etgold_cvar::CvarFlags::ARCHIVE);
        let _ = reg.register("pb_security", "1", etgold_cvar::CvarFlags::ARCHIVE);
        let _ = reg.register("pb_lan", "1", etgold_cvar::CvarFlags::ARCHIVE);
        empty.refresh_from_cvars(&reg);
        assert!(empty.config.enabled);
        assert_eq!(empty.config.system_mode, 0);
        assert_eq!(empty.config.sleep_ms, 120);
        assert_eq!(empty.config.security, 1);
        assert!(empty.config.lan_mode);
        assert!(empty.summary_line().contains("enabled, sleep=120ms"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

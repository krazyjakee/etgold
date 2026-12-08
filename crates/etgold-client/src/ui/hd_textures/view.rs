use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bevy_egui::egui;
use etgold_vfs::Vfs;

use super::installer::{HdTextures, InstallProgress, PackSlot};
use super::state::{
    ActivePackState, MIB, PackEdit, PackKind, PackStatus, PbrPackConfig, active_pack_state,
    configured_release, has_configured_release, has_outdated_installed_pak, pack_status,
};
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_primary_button, et_progress_bar, et_subwindow,
};

pub(in crate::ui) fn render_pack_info(ui: &mut egui::Ui) {
    ui.label("ETGold HD Texture & PBR Pack");
    ui.label(
        "Unified WebP HD diffuse and PBR textures for stock Wolf:ET maps, vehicles, models, and HUD.",
    );
    if let Some(release) = configured_release() {
        ui.label(format!(
            "Download size · {:.1} MiB",
            release.bytes as f64 / MIB
        ));
    } else {
        ui.colored_label(
            egui_colors::TEXT_MUTED,
            "Hosted download URL not configured yet.",
        );
    }
}

fn render_pbr_pack_info(ui: &mut egui::Ui, config: &PbrPackConfig) {
    ui.label("ETGold Authored PBR Sidecar Pack");
    ui.label("Normal, roughness, metallic, height, and AO maps for stock Wolf:ET maps.");
    if let Some(release) = &config.release {
        ui.label(format!(
            "Download size · {:.1} MiB",
            release.bytes as f64 / MIB
        ));
    } else {
        ui.colored_label(
            egui_colors::TEXT_MUTED,
            "Hosted PBR pack URL not configured yet (manual .pk3 install supported).",
        );
    }
}

fn render_slot_install_status(ui: &mut egui::Ui, slot: &PackSlot, kind: PackKind) {
    if let Some(job) = &slot.job {
        ui.ctx().request_repaint_after(Duration::from_millis(100));
        if job.cancel.load(Ordering::Relaxed) {
            ui.label("Cancelling download…");
        } else {
            match job.progress {
                InstallProgress::Downloading { bytes, total } => {
                    let frac = if total > 0 {
                        bytes as f32 / total as f32
                    } else {
                        0.0
                    };
                    et_progress_bar(
                        ui,
                        frac,
                        20.0,
                        format!(
                            "Downloading {:.1} / {:.1} MiB",
                            bytes as f64 / MIB,
                            total as f64 / MIB,
                        ),
                    );
                }
                InstallProgress::Verifying => {
                    ui.label("Verifying download…");
                }
                InstallProgress::Installing => {
                    ui.label(kind.installing_label());
                }
            }
            if et_cancel_button(ui, "CANCEL DOWNLOAD", egui::vec2(160.0, 24.0)).clicked() {
                job.cancel.store(true, Ordering::Relaxed);
            }
        }
    } else if slot.pending_edit.is_some() {
        ui.label(kind.pending_label());
    }
    if let Some(error) = &slot.error {
        ui.colored_label(egui_colors::ACCENT_CRIMSON, error);
    }
}

pub(in crate::ui) fn render_install_status(ui: &mut egui::Ui, pack: &HdTextures) {
    render_slot_install_status(ui, &pack.hd, PackKind::Hd);
}

fn render_pbr_options(
    ui: &mut egui::Ui,
    pack: &mut HdTextures,
    home: Option<&Path>,
    can_manage: bool,
) {
    let config = PbrPackConfig::from_env();
    et_subwindow(ui, "PBR SIDECAR PACK", |ui| {
        render_pbr_pack_info(ui, &config);
        ui.label("Strictly cosmetic — safe on sv_pure 1 servers.");
        let Some(home) = home else {
            ui.label("Set up the base game to manage PBR sidecars.");
            return;
        };

        let status = config.status(home);
        let outdated = config.has_outdated_installed_pak(home);
        let has_download = config.is_configured();
        if pack.pbr.job.is_none() {
            match status {
                PackStatus::Missing => {
                    ui.label("Not installed");
                }
                PackStatus::Incomplete => {
                    let msg = if outdated {
                        "Update available — re-download required to activate latest PBR pack"
                    } else {
                        "Installation incomplete"
                    };
                    ui.colored_label(egui_colors::ACCENT_GOLD, msg);
                }
                PackStatus::Disabled => {
                    ui.label("Installed · Disabled");
                }
                PackStatus::Enabled => {
                    // PBR sidecar `.pk3` packs stay strictly outside `Vfs` (`sv_pure 1` safe) and
                    // are discovered on map load by `CosmeticSidecarPacks`, so no VFS mount check
                    // or restart is required.
                    ui.colored_label(
                        egui_colors::ACCENT_COMPATIBLE,
                        "Installed · Enabled · Active on map load",
                    );
                }
            }
        }
        render_slot_install_status(ui, &pack.pbr, PackKind::Pbr);
        if !can_manage {
            ui.label("Return to the main menu to manage PBR sidecars.");
        }
        ui.add_enabled_ui(can_manage && !pack.pbr.is_busy(), |ui| {
            ui.horizontal_wrapped(|ui| {
                let size = egui::vec2(152.0, 24.0);
                match status {
                    PackStatus::Missing | PackStatus::Incomplete => {
                        let label = if outdated {
                            "UPDATE & ENABLE"
                        } else {
                            "INSTALL & ENABLE"
                        };
                        ui.add_enabled_ui(has_download, |ui| {
                            if et_primary_button(ui, label, size).clicked() {
                                pack.start_pbr_install(home);
                            }
                        });
                    }
                    PackStatus::Disabled => {
                        if et_primary_button(ui, "ENABLE", size).clicked() {
                            pack.pbr_request_edit(home, PackEdit::Enable);
                        }
                    }
                    PackStatus::Enabled => {
                        if et_button(ui, "DISABLE", size).clicked() {
                            pack.pbr_request_edit(home, PackEdit::Disable);
                        }
                    }
                }
                if status != PackStatus::Missing && et_cancel_button(ui, "REMOVE", size).clicked() {
                    pack.pbr_request_edit(home, PackEdit::Remove);
                }
            });
        });
    });
}

pub(in crate::ui) fn render_options(
    ui: &mut egui::Ui,
    pack: &mut HdTextures,
    home: Option<&Path>,
    vfs: Option<&Vfs>,
    can_manage: bool,
) {
    et_subwindow(ui, "HD TEXTURES", |ui| {
        render_pack_info(ui);
        ui.label("Also works on pure servers.");
        let Some(home) = home else {
            ui.label("Set up the base game to manage HD textures.");
            return;
        };

        let status = pack_status(home);
        let outdated = has_outdated_installed_pak(home);
        let has_download = has_configured_release();
        if pack.hd.job.is_none() {
            match status {
                PackStatus::Missing => {
                    ui.label("Not installed");
                }
                PackStatus::Incomplete => {
                    let msg = if outdated {
                        "Update available — re-download required to activate latest HD pack"
                    } else {
                        "Installation incomplete"
                    };
                    ui.colored_label(egui_colors::ACCENT_GOLD, msg);
                }
                PackStatus::Disabled => {
                    ui.label("Installed · Disabled");
                }
                PackStatus::Enabled => match vfs.and_then(|v| active_pack_state(home, v)) {
                    Some(ActivePackState::Active) => {
                        ui.colored_label(
                            egui_colors::ACCENT_COMPATIBLE,
                            "Installed · Enabled · Active",
                        );
                    }
                    Some(ActivePackState::NotMounted) => {
                        ui.colored_label(
                            egui_colors::ACCENT_GOLD,
                            "Installed · Enabled · Not loaded (restart to apply)",
                        );
                    }
                    None => {
                        ui.label("Installed · Enabled");
                    }
                },
            }
        }
        render_install_status(ui, pack);
        if !can_manage {
            ui.label("Return to the main menu to manage HD textures.");
        }
        ui.add_enabled_ui(can_manage && !pack.is_busy(), |ui| {
            ui.horizontal_wrapped(|ui| {
                let size = egui::vec2(152.0, 24.0);
                match status {
                    PackStatus::Missing | PackStatus::Incomplete => {
                        let label = if outdated {
                            "UPDATE & ENABLE"
                        } else {
                            "INSTALL & ENABLE"
                        };
                        ui.add_enabled_ui(has_download, |ui| {
                            if et_primary_button(ui, label, size).clicked() {
                                pack.start_install(home);
                            }
                        });
                    }
                    PackStatus::Disabled => {
                        if et_primary_button(ui, "ENABLE", size).clicked() {
                            pack.request_edit(home, PackEdit::Enable);
                        }
                    }
                    PackStatus::Enabled => {
                        if et_button(ui, "DISABLE", size).clicked() {
                            pack.request_edit(home, PackEdit::Disable);
                        }
                    }
                }
                if status != PackStatus::Missing && et_cancel_button(ui, "REMOVE", size).clicked() {
                    pack.request_edit(home, PackEdit::Remove);
                }
            });
        });
    });

    ui.add_space(6.0);
    render_pbr_options(ui, pack, home, can_manage);
}

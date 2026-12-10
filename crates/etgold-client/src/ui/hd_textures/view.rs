use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bevy_egui::egui;
use etgold_vfs::Vfs;

use super::installer::{HdTextures, InstallProgress};
use super::state::{
    ActivePackState, MIB, PackEdit, PackStatus, active_pack_state, configured_release,
    has_configured_release, has_outdated_installed_pak, pack_status,
};
use crate::i18n::{tr, tr_fmt};
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_primary_button, et_progress_bar, et_subwindow,
};

pub(in crate::ui) fn render_pack_info(ui: &mut egui::Ui) {
    ui.label(tr("ETGold HD Texture & PBR Pack"));
    ui.label(tr(
        "Unified WebP HD diffuse and PBR textures for stock Wolf:ET maps, vehicles, models, and HUD.",
    ));
    if let Some(release) = configured_release() {
        let size = format!("{:.1}", release.bytes as f64 / MIB);
        ui.label(tr_fmt("Download size · %s MiB", &[&size]));
    } else {
        ui.colored_label(
            egui_colors::TEXT_MUTED,
            tr("Hosted download URL not configured yet."),
        );
    }
}

pub(in crate::ui) fn render_install_status(ui: &mut egui::Ui, pack: &HdTextures) {
    let slot = &pack.hd;
    if let Some(job) = &slot.job {
        ui.ctx().request_repaint_after(Duration::from_millis(100));
        if job.cancel.load(Ordering::Relaxed) {
            ui.label(tr("Cancelling download…"));
        } else {
            match job.progress {
                InstallProgress::Downloading { bytes, total } => {
                    let frac = if total > 0 {
                        bytes as f32 / total as f32
                    } else {
                        0.0
                    };
                    let cur_mb = format!("{:.1}", bytes as f64 / MIB);
                    let total_mb = format!("{:.1}", total as f64 / MIB);
                    et_progress_bar(
                        ui,
                        frac,
                        20.0,
                        tr_fmt("Downloading %s / %s MiB", &[&cur_mb, &total_mb]),
                    );
                }
                InstallProgress::Verifying => {
                    ui.label(tr("Verifying download…"));
                }
                InstallProgress::Installing => {
                    ui.label(tr("Installing HD texture & PBR pack…"));
                }
            }
            if et_cancel_button(ui, &tr("CANCEL DOWNLOAD"), egui::vec2(160.0, 24.0)).clicked() {
                job.cancel.store(true, Ordering::Relaxed);
            }
        }
    } else if slot.pending_edit.is_some() {
        ui.label(tr("Finishing texture pack changes…"));
    }
    if let Some(error) = &slot.error {
        ui.colored_label(egui_colors::ACCENT_CRIMSON, error);
    }
}

pub(in crate::ui) fn render_options(
    ui: &mut egui::Ui,
    pack: &mut HdTextures,
    home: Option<&Path>,
    vfs: Option<&Vfs>,
    can_manage: bool,
) {
    et_subwindow(ui, &tr("HD TEXTURE & PBR PACK"), |ui| {
        render_pack_info(ui);
        ui.label(tr("Strictly cosmetic — safe on sv_pure 1 servers."));
        let Some(home) = home else {
            ui.label(tr(
                "Set up the base game to manage the HD texture & PBR pack.",
            ));
            return;
        };

        let status = pack_status(home);
        let outdated = has_outdated_installed_pak(home);
        let has_download = has_configured_release();
        if pack.hd.job.is_none() {
            match status {
                PackStatus::Missing => {
                    ui.label(tr("Not installed"));
                }
                PackStatus::Incomplete => {
                    let msg = if outdated {
                        tr(
                            "Update available — re-download required to activate latest \
                             HD & PBR pack",
                        )
                    } else {
                        tr("Installation incomplete")
                    };
                    ui.colored_label(egui_colors::ACCENT_GOLD, msg);
                }
                PackStatus::Disabled => {
                    ui.label(tr("Installed · Disabled"));
                }
                PackStatus::Enabled => match vfs.and_then(|v| active_pack_state(home, v)) {
                    Some(ActivePackState::Active) => {
                        ui.colored_label(
                            egui_colors::ACCENT_COMPATIBLE,
                            tr("Installed · Enabled · Active"),
                        );
                    }
                    Some(ActivePackState::NotMounted) => {
                        ui.colored_label(
                            egui_colors::ACCENT_GOLD,
                            tr("Installed · Enabled · Not loaded (restart to apply)"),
                        );
                    }
                    None => {
                        ui.label(tr("Installed · Enabled"));
                    }
                },
            }
        }
        render_install_status(ui, pack);
        if !can_manage {
            ui.label(tr(
                "Return to the main menu to manage the HD texture & PBR pack.",
            ));
        }
        ui.add_enabled_ui(can_manage && !pack.is_busy(), |ui| {
            ui.horizontal_wrapped(|ui| {
                let size = egui::vec2(152.0, 24.0);
                match status {
                    PackStatus::Missing | PackStatus::Incomplete => {
                        let label = if outdated {
                            tr("UPDATE & ENABLE")
                        } else {
                            tr("INSTALL & ENABLE")
                        };
                        ui.add_enabled_ui(has_download, |ui| {
                            if et_primary_button(ui, &label, size).clicked() {
                                pack.start_install(home);
                            }
                        });
                    }
                    PackStatus::Disabled => {
                        if et_primary_button(ui, &tr("ENABLE"), size).clicked() {
                            pack.request_edit(home, PackEdit::Enable);
                        }
                    }
                    PackStatus::Enabled => {
                        if et_button(ui, &tr("DISABLE"), size).clicked() {
                            pack.request_edit(home, PackEdit::Disable);
                        }
                    }
                }
                if status != PackStatus::Missing
                    && et_cancel_button(ui, &tr("REMOVE"), size).clicked()
                {
                    pack.request_edit(home, PackEdit::Remove);
                }
            });
        });
    });
}

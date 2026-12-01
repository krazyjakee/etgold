//! Bevy integration: [`HudComponentTag`] placement, HUD cvars / console commands and saving.

use std::path::PathBuf;

use bevy::prelude::*;
use etgold_cvar::{CvarFlags, CvarRegistry};

use crate::cmd::{CommandRegistry, LocalCommandEvent, home_game_dir, write_file_in};
use crate::ui::console::ConsolePrintEvent;
use crate::ui::hud::HudAnchor;
use crate::ui::state::CvarStore;
use crate::ui::virtual_screen::VRect;

use super::{HUD_JSON_VERSION, HudLayout};

/// Binds a `bevy_ui` node (positioned by [`HudAnchor`]) to a HUD component.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct HudComponentTag {
    /// Component name.
    pub name: &'static str,
    /// Rectangle the node was authored at (stock layout, `640x480`).
    pub authored: VRect,
    /// Hide via `Node::display` when the component is invisible (`false` when the owning module
    /// already drives `display` itself and consults [`HudLayout::draws`]).
    pub owns_display: bool,
}

impl HudComponentTag {
    /// Tag a node authored at `authored` inside component `name`.
    #[must_use]
    pub const fn new(name: &'static str, authored: VRect) -> Self {
        Self {
            name,
            authored,
            owns_display: true,
        }
    }

    /// Tag that only moves the node (its module toggles `display`).
    #[must_use]
    pub const fn placement_only(name: &'static str, authored: VRect) -> Self {
        Self {
            name,
            authored,
            owns_display: false,
        }
    }
}

/// Moves / resizes / hides every [`HudComponentTag`] node from the active HUD layout.
#[allow(clippy::type_complexity)]
pub fn apply_hud_layout_system(
    layout: Res<HudLayout>,
    mut nodes: Query<(Ref<HudComponentTag>, &mut HudAnchor, &mut Node)>,
) {
    let all = layout.is_changed();
    for (tag, mut anchor, mut node) in &mut nodes {
        if !all && !tag.is_added() && !tag.is_changed() {
            continue;
        }
        if let Some(target) = layout.map(tag.name, tag.authored)
            && *anchor != target
        {
            *anchor = target;
        }
        if tag.owns_display {
            let visible = layout
                .placement(tag.name)
                .is_none_or(|p| p.component.visible);
            let display = if visible {
                Display::Flex
            } else {
                Display::None
            };
            if node.display != display {
                node.display = display;
            }
        }
    }
}

pub fn register_hud_layout_cvars(reg: &mut CvarRegistry) {
    let _ = reg.register("cg_altHud", "0", CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_draw2D", 1, CvarFlags::ARCHIVE);
}

/// HUD layout console commands.
pub const HUD_COMMANDS: &[(&str, &str)] = &[
    ("edithud", "Opens / closes the HUD editor."),
    ("savehud", "Saves the user HUDs to the profile HUD file."),
    (
        "loadhud",
        "Reloads the HUD file, or selects a HUD: loadhud [name|number].",
    ),
    ("listhuds", "Lists the available HUDs."),
];

fn register_hud_commands_system(registry: Option<ResMut<CommandRegistry>>) {
    let Some(mut registry) = registry else {
        return;
    };
    for (name, desc) in HUD_COMMANDS {
        registry.add_local(name, desc);
    }
}

/// `profiles/<cl_profile>/huds/hud_v9.dat` (or `huds/hud_v9.dat` without a profile), relative
/// to `fs_homepath/<fs_game>`.
#[must_use]
pub fn hud_file_rel_path(profile: Option<&str>) -> String {
    let file = format!("huds/hud_v{HUD_JSON_VERSION}.dat");
    match profile {
        Some(p) => crate::profile::profile_rel_path(p, &file),
        None => file,
    }
}

fn hud_file_path(cvars: &CvarRegistry) -> Option<(PathBuf, String)> {
    let rel = hud_file_rel_path(crate::profile::active_profile(cvars).as_deref());
    let dir = home_game_dir(cvars)?;
    Some((dir, rel))
}

/// Writes the user HUDs; returns the written path.
pub fn save_huds(layout: &mut HudLayout, cvars: &CvarRegistry) -> Result<PathBuf, String> {
    let (dir, rel) = hud_file_path(cvars).ok_or("fs_homepath is not set")?;
    let path = write_file_in(&dir, &rel, &layout.to_json()).map_err(|e| e.to_string())?;
    layout.dirty = false;
    Ok(path)
}

/// Loads the HUD file whenever the profile / home path changes, and applies `cg_altHud` /
/// `cg_draw2D`.
fn sync_hud_layout_system(
    cvars: Res<CvarStore>,
    mut layout: ResMut<HudLayout>,
    mut loaded_from: Local<Option<PathBuf>>,
    mut last_alt: Local<Option<String>>,
    mut print: MessageWriter<ConsolePrintEvent>,
) {
    if !cvars.is_changed() && last_alt.is_some() {
        return;
    }
    let path = hud_file_path(&cvars.0).map(|(dir, rel)| dir.join(rel));
    if *loaded_from != path {
        loaded_from.clone_from(&path);
        if let Some(text) = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
            match layout.load_user_huds(&text) {
                Ok(n) => info!("HUD: loaded {n} user HUD(s) from {:?}", path),
                Err(err) => warn!("HUD: failed to parse {:?}: {err}", path),
            }
        }
        *last_alt = None;
    }

    let draw_2d = cvars.0.get_i32("cg_draw2D").unwrap_or(1) != 0;
    if layout.draw_2d != draw_2d {
        layout.draw_2d = draw_2d;
    }
    let alt = cvars.0.get_str("cg_altHud").unwrap_or("0").to_owned();
    if last_alt.as_deref() != Some(alt.as_str()) {
        if !layout.select(&alt) {
            print.write(ConsolePrintEvent(format!(
                "^3WARNING hud {alt} is not available, defaulting to 0"
            )));
        } else if alt.trim() != "0" {
            print.write(ConsolePrintEvent(format!(
                "Setting hud to: '{}'",
                layout.active_hud().name
            )));
        }
        *last_alt = Some(alt);
    }
}

/// `edithud`, `savehud`, `loadhud`, `listhuds`.
fn handle_hud_commands_system(
    mut events: MessageReader<LocalCommandEvent>,
    mut cvars: ResMut<CvarStore>,
    mut layout: ResMut<HudLayout>,
    mut print: MessageWriter<ConsolePrintEvent>,
) {
    for ev in events.read() {
        match ev.name().as_str() {
            "edithud" => {
                layout.editing = !layout.editing;
                if !layout.editing && layout.dirty {
                    save_and_report(&mut layout, &cvars.0, &mut print);
                }
            }
            "savehud" => save_and_report(&mut layout, &cvars.0, &mut print),
            "loadhud" => {
                if ev.0.argc() >= 2 {
                    let _ = cvars.0.set("cg_altHud", ev.0.argv(1).trim());
                } else if let Some((dir, rel)) = hud_file_path(&cvars.0) {
                    let path = dir.join(rel);
                    let result = std::fs::read_to_string(&path)
                        .map_err(|e| e.to_string())
                        .and_then(|text| layout.load_user_huds(&text));
                    let msg = match result {
                        Ok(n) => {
                            let alt = cvars.0.get_str("cg_altHud").unwrap_or("0").to_owned();
                            layout.select(&alt);
                            format!("Loaded {n} HUD(s) from {}", path.display())
                        }
                        Err(err) => format!("^1Failed to load {}: {err}", path.display()),
                    };
                    print.write(ConsolePrintEvent(msg));
                }
            }
            "listhuds" => {
                for (i, hud) in layout.huds.iter().enumerate() {
                    let marker = if i == layout.active { "*" } else { " " };
                    let kind = if hud.builtin { "built-in" } else { "user" };
                    print.write(ConsolePrintEvent(format!(
                        "{marker}{i:2}: {} ({kind})",
                        hud.name
                    )));
                }
            }
            _ => {}
        }
    }
}

fn save_and_report(
    layout: &mut HudLayout,
    cvars: &CvarRegistry,
    print: &mut MessageWriter<ConsolePrintEvent>,
) {
    match save_huds(layout, cvars) {
        Ok(path) => print.write(ConsolePrintEvent(format!(
            "Saved HUDs to {}",
            path.display()
        ))),
        Err(err) => print.write(ConsolePrintEvent(format!("^1Failed to save HUDs: {err}"))),
    };
}

/// HUD component registry, profiles, `cg_altHud` / `cg_draw2D` and HUD commands.
pub struct HudLayoutPlugin;

impl Plugin for HudLayoutPlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut cvars) = app.world_mut().get_resource_mut::<CvarStore>() {
            register_hud_layout_cvars(&mut cvars.0);
        }
        app.init_resource::<HudLayout>()
            .add_systems(Startup, register_hud_commands_system)
            .add_systems(
                Update,
                (
                    sync_hud_layout_system,
                    handle_hud_commands_system.after(crate::cmd::CmdSystems::Execute),
                    apply_hud_layout_system,
                )
                    .chain()
                    .before(crate::ui::hud::layout_hud_system),
            );
    }
}

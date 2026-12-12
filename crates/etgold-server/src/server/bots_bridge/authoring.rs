//! In-game live goal & navmesh authoring commands (`bot goal_*`, `bot nav_*`) with strict
//! permission/cheat validation and path-traversal protection.

mod goal_cmds;
mod nav_cmds;
mod toml_io;

use std::path::{Component, Path, PathBuf};

use etgold_bsp::EGW_HARD_COORD_BOUND;
use etgold_physics::angle_vectors;
use glam::Vec3;

#[cfg(test)]
pub(super) use toml_io::parse_navlinks_toml;

use super::commands::BotCommandCaller;
use crate::server::DedicatedServer;

/// Maximum allowed length of a sanitized authored map filename stem.
const MAX_MAP_STEM_LEN: usize = 96;

/// Strictly validate and sanitize a map stem for writing under `<fs_homepath>/<fs_game>/maps/`.
///
/// Rejects empty strings, `.`/`..`, any `/`, `\`, NUL, `:`, whitespace, control characters,
/// or non-ASCII characters so untrusted arguments can never escape `maps/`.
pub(super) fn sanitize_authoring_map_stem(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("map name is empty".to_owned());
    }
    if trimmed.len() > MAX_MAP_STEM_LEN {
        return Err(format!(
            "map name exceeds maximum length ({MAX_MAP_STEM_LEN})"
        ));
    }
    if trimmed == "."
        || trimmed == ".."
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.contains(':')
    {
        return Err(format!(
            "invalid map name '{trimmed}': path traversal and separators are forbidden"
        ));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(format!(
            "invalid map name '{trimmed}': only ASCII letters, digits, '_', and '-' are allowed"
        ));
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn is_valid_world_pos(v: Vec3) -> bool {
    v.is_finite()
        && v.x.abs() <= EGW_HARD_COORD_BOUND
        && v.y.abs() <= EGW_HARD_COORD_BOUND
        && v.z.abs() <= EGW_HARD_COORD_BOUND
}

fn parse_vec3_tokens(x_s: &str, y_s: &str, z_s: &str) -> Option<Vec3> {
    let x = x_s.trim().parse::<f32>().ok()?;
    let y = y_s.trim().parse::<f32>().ok()?;
    let z = z_s.trim().parse::<f32>().ok()?;
    let v = Vec3::new(x, y, z);
    v.is_finite().then_some(v)
}

impl DedicatedServer {
    /// Validate that `caller` is authorized to execute live bot authoring commands (`sv_cheats 1`
    /// or server console/RCON authorization).
    pub(super) fn check_authoring_permission(
        &self,
        caller: BotCommandCaller,
    ) -> Result<(), String> {
        match caller {
            BotCommandCaller::ConsoleOrRcon => Ok(()),
            BotCommandCaller::Client {
                slot_idx, is_admin, ..
            } => {
                let cheats = self.state.cvars.get_i32("sv_cheats").unwrap_or(0) != 0;
                if is_admin || cheats {
                    Ok(())
                } else {
                    tracing::debug!(
                        slot_idx,
                        "rejected unauthorized client bot authoring command"
                    );
                    Err(
                        "Permission denied: bot authoring requires sv_cheats 1 or server \
                         console/RCON authorization.\n"
                            .to_owned(),
                    )
                }
            }
        }
    }

    /// Resolve a safe write path strictly inside `<fs_homepath>/<fs_game>/maps/<stem><suffix>`.
    pub(super) fn resolve_safe_maps_write_path(
        &self,
        raw_map_name: &str,
        suffix: &str,
    ) -> Result<(String, PathBuf), String> {
        let Some(home_game_dir) = self.state.home_game_dir() else {
            return Err(
                "Cannot write map authoring file: fs_homepath or fs_game is invalid or unset."
                    .to_owned(),
            );
        };
        let stem = sanitize_authoring_map_stem(raw_map_name)?;
        let file_name = format!("{stem}{suffix}");
        let rel_file = Path::new(&file_name);
        let mut comps = rel_file.components();
        if !matches!(
            (comps.next(), comps.next()),
            (Some(Component::Normal(_)), None)
        ) {
            return Err(format!("invalid target filename '{file_name}'"));
        }
        let maps_dir = home_game_dir.join("maps");
        let full_path = maps_dir.join(rel_file);
        if full_path.parent() != Some(maps_dir.as_path()) {
            return Err("resolved path escaped maps directory".to_owned());
        }
        Ok((stem, full_path))
    }
}

/// Convert caller view angles `[pitch, yaw, roll]` to a unit forward vector in id Tech 3 Z-up.
pub(super) fn forward_dir_from_angles(view_angles: Vec3) -> Vec3 {
    let (fwd, _, _) = angle_vectors(view_angles);
    if fwd.is_finite() && fwd.length_squared() > 1e-6 {
        let n = fwd.normalize();
        Vec3::new(
            if n.x.abs() < 1e-6 { 0.0 } else { n.x },
            if n.y.abs() < 1e-6 { 0.0 } else { n.y },
            if n.z.abs() < 1e-6 { 0.0 } else { n.z },
        )
    } else {
        Vec3::X
    }
}

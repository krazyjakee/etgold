//! Live navmesh authoring commands (`bot nav_rebake`, `nav_link_add`, `nav_link_remove`) and
//! `.navlinks.toml` persistence/overlay loading.

use std::fs;

use etgold_bsp::{MAX_NAV_OFFMESH_LINKS, NavOffMeshLink};
use etgold_cvar::CmdArgs;

use super::toml_io::{
    parse_nav_link_kind, parse_navlinks_toml, serialize_navlinks_toml, write_text_atomic,
};
use super::{is_valid_world_pos, parse_vec3_tokens};
use crate::bots::DEFAULT_NAV_SNAP_DISTANCE;
use crate::server::DedicatedServer;
use crate::server::bots_bridge::commands::{BotCommandCaller, parse_bool_toggle};

impl DedicatedServer {
    /// Load and merge any persisted `.navlinks.toml` custom off-mesh overrides for `map_name` onto
    /// the currently active navmesh.
    pub(in crate::server::bots_bridge) fn load_and_apply_navlinks_override(
        &mut self,
        map_name: &str,
    ) -> usize {
        let Ok((_, path)) = self.resolve_safe_maps_write_path(map_name, ".navlinks.toml") else {
            return 0;
        };
        if !path.is_file() {
            return 0;
        }
        let Ok(bytes) = fs::read(&path) else {
            return 0;
        };
        let text = etgold_vfs::decode_et_text(&bytes);
        let entries = match parse_navlinks_toml(&text) {
            Ok(e) => e,
            Err(err) => {
                tracing::warn!(path = %path.display(), %err, "ignoring invalid .navlinks.toml");
                return 0;
            }
        };
        let Some(mut nav) = self.state.world.navmesh().cloned() else {
            return 0;
        };
        let mut added = 0usize;
        for entry in entries {
            if nav.offmesh_links.len() >= MAX_NAV_OFFMESH_LINKS {
                break;
            }
            let duplicate = nav.offmesh_links.iter().any(|existing| {
                existing.area_flags == entry.area_flags
                    && existing.start.distance_squared(entry.start) < 1.0
                    && existing.end.distance_squared(entry.end) < 1.0
            });
            if duplicate {
                continue;
            }
            let start_poly = nav
                .find_nearest_poly(entry.start, DEFAULT_NAV_SNAP_DISTANCE)
                .map(|(p, _, _)| p);
            let end_poly = nav
                .find_nearest_poly(entry.end, DEFAULT_NAV_SNAP_DISTANCE)
                .map(|(p, _, _)| p);
            nav.offmesh_links.push(NavOffMeshLink {
                start: entry.start,
                end: entry.end,
                radius: entry.radius,
                area_flags: entry.area_flags,
                bidirectional: entry.bidirectional,
                start_poly,
                end_poly,
            });
            added += 1;
        }
        if added > 0 {
            self.set_navmesh(Some(nav));
            self.bot_runtime.invalidate_nav_caches();
        }
        self.bot_runtime
            .active_script_summary
            .navlinks_override_path = Some(path.to_string_lossy().into_owned());
        self.bot_runtime
            .active_script_summary
            .navlinks_override_count = added;
        added
    }

    pub(in crate::server::bots_bridge) fn handle_nav_rebake(
        &mut self,
        caller: BotCommandCaller,
    ) -> String {
        if let Err(msg) = self.check_authoring_permission(caller) {
            return msg;
        }
        let map_name = self.state.world.map_name.clone();
        if map_name.trim().is_empty() {
            return "Cannot rebake navmesh: no active map loaded.\n".to_owned();
        }
        let fs_homepath = self.state.config.fs_homepath.clone();
        let (nav, cache_path) =
            match self
                .bot_runtime
                .rebake_navmesh_from_vfs(&self.state.vfs, &fs_homepath, &map_name)
            {
                Ok(res) => res,
                Err(err) => return format!("Failed to rebake navmesh: {err}\n"),
            };
        let tiles = nav.tiles.len();
        let polys = nav.total_polys();
        self.set_navmesh(Some(nav));
        let custom_links = self.load_and_apply_navlinks_override(&map_name);
        let total_offmesh = self
            .state
            .world
            .navmesh()
            .map_or(0, |n| n.offmesh_links.len());
        let cache_note = cache_path.map_or_else(
            || "no disk cache".to_owned(),
            |p| format!("cached to {}", p.display()),
        );
        format!(
            "Re-baked navmesh for '{map_name}': {tiles} tile(s), {polys} poly(s), \
             {total_offmesh} off-mesh link(s) ({custom_links} custom override(s)) [{cache_note}].\n"
        )
    }

    pub(in crate::server::bots_bridge) fn handle_nav_link_add(
        &mut self,
        args: &CmdArgs,
        caller: BotCommandCaller,
    ) -> String {
        if let Err(msg) = self.check_authoring_permission(caller) {
            return msg;
        }
        if args.argc() < 9 {
            return "Usage: bot nav_link_add <ladder|jump|drop|teleport> <x1 y1 z1> <x2 y2 z2> \
                    [bidir]\n"
                .to_owned();
        }
        let Some((area_flags, kind_label, default_bidir)) = parse_nav_link_kind(args.argv(2))
        else {
            return format!(
                "Unknown nav link kind '{}' (expected ladder, jump, drop, or teleport).\n",
                args.argv(2)
            );
        };
        let Some(start) = parse_vec3_tokens(args.argv(3), args.argv(4), args.argv(5)) else {
            return "Invalid start coordinates (expected finite x1 y1 z1).\n".to_owned();
        };
        let Some(end) = parse_vec3_tokens(args.argv(6), args.argv(7), args.argv(8)) else {
            return "Invalid end coordinates (expected finite x2 y2 z2).\n".to_owned();
        };
        if !is_valid_world_pos(start) || !is_valid_world_pos(end) {
            return "Off-mesh link coordinates out of valid world bounds.\n".to_owned();
        }
        if start.distance_squared(end) <= 1.0 {
            return "Off-mesh link start and end points must be distinct.\n".to_owned();
        }
        let bidirectional = if args.argc() >= 10 {
            let tok = args.argv(9).trim();
            if tok.eq_ignore_ascii_case("bidir") || tok.eq_ignore_ascii_case("both") {
                true
            } else if tok.eq_ignore_ascii_case("unidir") || tok.eq_ignore_ascii_case("oneway") {
                false
            } else {
                let Some(b) = parse_bool_toggle(tok) else {
                    return format!("Invalid bidirectional flag '{tok}' (expected 0 or 1).\n");
                };
                b
            }
        } else {
            default_bidir
        };

        let Some(mut nav) = self.state.world.navmesh().cloned() else {
            return "No active navmesh loaded (run 'bot nav_rebake' first).\n".to_owned();
        };
        if nav.offmesh_links.len() >= MAX_NAV_OFFMESH_LINKS {
            return format!(
                "Navmesh already at maximum off-mesh link cap ({MAX_NAV_OFFMESH_LINKS}).\n"
            );
        }

        let start_poly = nav
            .find_nearest_poly(start, DEFAULT_NAV_SNAP_DISTANCE)
            .map(|(p, _, _)| p);
        let end_poly = nav
            .find_nearest_poly(end, DEFAULT_NAV_SNAP_DISTANCE)
            .map(|(p, _, _)| p);
        let new_idx = nav.offmesh_links.len();
        nav.offmesh_links.push(NavOffMeshLink {
            start,
            end,
            radius: 32.0,
            area_flags,
            bidirectional,
            start_poly,
            end_poly,
        });
        let persist_note = self.persist_navlinks_if_possible(&nav.offmesh_links);
        self.set_navmesh(Some(nav));
        self.bot_runtime.invalidate_nav_caches();

        format!(
            "Added off-mesh {kind_label} link #{new_idx} ({:.1},{:.1},{:.1}) -> \
             ({:.1},{:.1},{:.1}) bidir={}{persist_note}.\n",
            start.x,
            start.y,
            start.z,
            end.x,
            end.y,
            end.z,
            u8::from(bidirectional),
        )
    }

    pub(in crate::server::bots_bridge) fn handle_nav_link_remove(
        &mut self,
        args: &CmdArgs,
        caller: BotCommandCaller,
    ) -> String {
        if let Err(msg) = self.check_authoring_permission(caller) {
            return msg;
        }
        if args.argc() < 3 {
            return "Usage: bot nav_link_remove <index>\n".to_owned();
        }
        let Ok(index) = args.argv(2).trim().parse::<usize>() else {
            return format!("Invalid off-mesh link index '{}'.\n", args.argv(2));
        };
        let Some(mut nav) = self.state.world.navmesh().cloned() else {
            return "No active navmesh loaded.\n".to_owned();
        };
        if index >= nav.offmesh_links.len() {
            return format!(
                "Off-mesh link index {index} out of range (count={}).\n",
                nav.offmesh_links.len()
            );
        }
        nav.offmesh_links.remove(index);
        let remaining = nav.offmesh_links.len();
        let persist_note = self.persist_navlinks_if_possible(&nav.offmesh_links);
        self.set_navmesh(Some(nav));
        self.bot_runtime.invalidate_nav_caches();
        format!("Removed off-mesh link #{index} ({remaining} remaining){persist_note}.\n")
    }

    fn persist_navlinks_if_possible(&mut self, links: &[NavOffMeshLink]) -> String {
        let map_name = self.state.world.map_name.clone();
        let Ok((stem, path)) = self.resolve_safe_maps_write_path(&map_name, ".navlinks.toml")
        else {
            return String::new();
        };
        let toml = serialize_navlinks_toml(&stem, links);
        match write_text_atomic(&path, &toml) {
            Ok(()) => {
                self.bot_runtime
                    .active_script_summary
                    .navlinks_override_path = Some(path.to_string_lossy().into_owned());
                self.bot_runtime
                    .active_script_summary
                    .navlinks_override_count = links.len();
                format!(" (saved to {})", path.display())
            }
            Err(err) => {
                tracing::warn!(path = %path.display(), %err, "failed to persist .navlinks.toml");
                String::new()
            }
        }
    }
}

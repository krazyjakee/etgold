//! Native host adapter for classic BSP objective triggers. Only data from
//! matching map handlers is used. Never run map text as console commands.
use super::*;
use crate::bots::classic_modes::{MAX_MAP_SCRIPT_BYTES, MapScriptAnalysis, MapScriptCommand};
use crate::game_abi::GameEngineBridge;

type Block = HashMap<String, String>;

/// Brush-only triggers often omit origin. Inline model bounds for these
/// triggers are already in BSP world coordinates.
pub(crate) fn locate_trigger(e: &mut Block, world: &dyn etgold_physics::CollisionWorld) {
    if matches!(
        class(e),
        "trigger_objective_info" | "trigger_flagonly_multiple" | "trigger_flagonly"
    ) && !e.contains_key("origin")
        && let Some(model) = e
            .get("model")
            .and_then(|m| m.strip_prefix('*'))
            .and_then(|m| m.parse::<usize>().ok())
        && model > 0
        && model < world.num_inline_models()
        && let Some((mins, maxs)) = world.inline_model_bounds(model)
    {
        let mid = (mins + maxs) * 0.5;
        if mid.is_finite() {
            e.insert("origin".into(), format!("{} {} {}", mid.x, mid.y, mid.z));
        }
    }
}

impl MapObjectives {
    pub(crate) fn from_host_map(text: &str, engine: &mut dyn GameEngineBridge) -> Self {
        let mut blocks = parse_entity_blocks(text);
        if !blocks.iter().any(|e| {
            matches!(
                class(e),
                "trigger_objective_info"
                    | "team_WOLF_checkpoint"
                    | "trigger_flagonly_multiple"
                    | "trigger_flagonly"
            )
        }) || blocks.iter().any(|e| class(e) == "egw_objective")
        {
            return Self::from_blocks(blocks);
        }
        let map = engine.cvar_string("mapname");
        let mut script = MapScriptAnalysis::default();
        if !map.is_empty()
            && !map.contains(['/', '\\', ':', '\0'])
            && !map.contains("..")
            && let Some((handle, len)) = engine.fs_open_read(&format!("maps/{map}.script"))
        {
            if len > 0 && len as usize <= MAX_MAP_SCRIPT_BYTES {
                let data = engine.fs_read(handle, len as usize);
                script = MapScriptAnalysis::parse(&etgold_vfs::decode_et_text(&data));
            }
            engine.fs_close(handle);
        }
        for block in &mut blocks {
            locate_trigger(block, engine.collision_world());
        }
        translate(&mut blocks, &script);
        Self::from_blocks(blocks)
    }
}

fn class(e: &Block) -> &str {
    e.get("classname").map_or("", String::as_str)
}

fn flags(e: &Block) -> u32 {
    e.get("spawnflags")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

fn translate(blocks: &mut Vec<Block>, script: &MapScriptAnalysis) {
    let mut targets = HashMap::new();
    for (index, ent) in blocks.iter().enumerate() {
        if matches!(class(ent), "func_constructible" | "func_explosive")
            && let Some(name) = ent.get("targetname").filter(|s| !s.is_empty())
        {
            targets.insert(name.to_ascii_lowercase(), index);
        }
    }
    let mut added = Vec::new();
    for ent in blocks.iter() {
        if class(ent) != "trigger_objective_info" || added.len() == MAX_OBJECTIVES {
            continue;
        }
        let Some(target) = ent.get("target") else {
            continue;
        };
        let Some(&idx) = targets.get(&target.to_ascii_lowercase()) else {
            continue;
        };
        let obj = &blocks[idx];
        let build = class(obj) == "func_constructible";
        let owner = if build && flags(obj) & 12 != 0 {
            (flags(obj) >> 2) & 3
        } else {
            flags(ent) & 3
        };
        let team = match owner {
            1 => "axis",
            2 => "allies",
            _ => continue,
        };
        let Some(origin) = ent.get("origin").or_else(|| obj.get("origin")) else {
            continue;
        };
        let label = ent
            .get("shortname")
            .or_else(|| ent.get("track"))
            .unwrap_or(target);
        let mut def = Block::from([
            ("classname".into(), "egw_objective".into()),
            ("objective_id".into(), format!("bsp_{idx}")),
            ("objective_name".into(), label.clone()),
            (
                "kind".into(),
                if build {
                    "constructible"
                } else {
                    "destructible"
                }
                .into(),
            ),
            ("team".into(), team.into()),
            ("origin".into(), origin.clone()),
            ("rebuildable".into(), (build as u8).to_string()),
        ]);
        let name = obj.get("scriptname").unwrap_or(target);
        announcements(
            script,
            name,
            &mut def,
            &[
                ("built final", "announce_built"),
                ("death", "announce_destroyed"),
            ],
        );
        added.push(def);
    }
    for flag in blocks
        .iter_mut()
        .filter(|e| class(e) == "team_WOLF_checkpoint")
        .take(MAX_CAPTURE_FLAGS)
    {
        if let Some(name) = flag
            .get("scriptname")
            .or_else(|| flag.get("targetname"))
            .cloned()
        {
            flag.entry("flag_id".into()).or_insert_with(|| name.clone());
            announcements(
                script,
                &name,
                flag,
                &[
                    ("trigger axis_capture", "announce_captured_axis"),
                    ("trigger allied_capture", "announce_captured_allies"),
                ],
            );
        }
    }
    if !blocks
        .iter()
        .any(|e| matches!(class(e), "egw_carryable" | "egw_dropoff_zone"))
    {
        translate_delivery(blocks, &mut added);
    }
    blocks.extend(added);
}

fn translate_delivery(blocks: &[Block], added: &mut Vec<Block>) {
    for (flag_class, team, mask) in [
        ("team_CTF_redflag", "allies", 1),
        ("team_CTF_blueflag", "axis", 2),
    ] {
        let mut count = 0;
        let mut items = Vec::new();
        for (idx, flag) in blocks
            .iter()
            .enumerate()
            .filter(|(_, e)| class(e) == flag_class)
            .take(MAX_CARRYABLES)
        {
            let Some(origin) = flag.get("origin") else {
                continue;
            };
            let quantity = flag
                .get("count")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, MAX_CARRYABLES);
            for n in 0..quantity.min(MAX_CARRYABLES - count) {
                let mut item = Block::from([
                    ("classname".into(), "egw_carryable".into()),
                    ("objective_id".into(), format!("bsp_item_{idx}_{n}")),
                    ("carryable_id".into(), format!("bsp_{team}")),
                    ("team".into(), team.into()),
                    ("origin".into(), origin.clone()),
                ]);
                for (from, to) in [("message", "objective_name"), ("model", "model")] {
                    if let Some(value) = flag.get(from) {
                        item.insert(to.into(), value.clone());
                    }
                }
                items.push(item);
                count += 1;
            }
        }
        if count == 0 {
            continue;
        }
        let mut zones = 0;
        for (idx, zone) in blocks
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                matches!(class(e), "trigger_flagonly_multiple" | "trigger_flagonly")
                    && (flags(e) & 3 == 0 || flags(e) & mask != 0)
            })
            .take(MAX_DROPOFF_ZONES)
        {
            let mut dropoff = Block::from([
                ("classname".into(), "egw_dropoff_zone".into()),
                ("objective_id".into(), format!("bsp_drop_{team}_{idx}")),
                ("carryable_id".into(), format!("bsp_{team}")),
                ("team".into(), team.into()),
                ("required_count".into(), count.to_string()),
            ]);
            for key in ["model", "origin"] {
                if let Some(value) = zone.get(key) {
                    dropoff.insert(key.into(), value.clone());
                }
            }
            added.push(dropoff);
            zones += 1;
        }
        if zones > 0 {
            added.extend(items);
        }
    }
}

fn announcements(script: &MapScriptAnalysis, name: &str, out: &mut Block, keys: &[(&str, &str)]) {
    let Some(block) = script
        .blocks
        .iter()
        .find(|b| b.name.eq_ignore_ascii_case(name))
    else {
        return;
    };
    for &(event, key) in keys {
        if let Some(handler) = block
            .handlers
            .iter()
            .find(|h| h.event.eq_ignore_ascii_case(event))
            && let Some(text) = handler.commands.iter().find_map(|c| match c {
                MapScriptCommand::Announce(text) => Some(text),
                _ => None,
            })
        {
            out.entry(key.into()).or_insert_with(|| text.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn construction_uses_trigger_origin_builder_and_authored_announcement() {
        let mut blocks = parse_entity_blocks(
            r#"
            { "classname" "func_constructible" "targetname" "pump" "spawnflags" "8" }
            { "classname" "trigger_objective_info" "target" "pump" "spawnflags" "1"
              "shortname" "Pump" "origin" "100 20 5" }
        "#,
        );
        let script =
            MapScriptAnalysis::parse("pump\n{\nbuilt final\n{\nwm_announce \"Pump ready!\"\n}\n}");
        translate(&mut blocks, &script);
        let map = MapObjectives::from_blocks(blocks);
        assert!(map.can_build(0, EntityTeam::Allies));
        assert!(!map.can_build(0, EntityTeam::Axis));
        let def = &map.objectives()[0].def;
        assert_eq!(def.origin, Vec3::new(100.0, 20.0, 5.0));
        assert_eq!(def.announce_built.as_deref(), Some("Pump ready!"));
    }
}

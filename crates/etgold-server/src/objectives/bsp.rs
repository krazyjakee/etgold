//! Native host adapter for classic BSP objective triggers. Only data from
//! matching map handlers is used. Never run map text as console commands.
use std::collections::HashSet;

use super::*;
use crate::bots::classic_modes::{
    MAX_MAP_SCRIPT_BYTES, MapScriptAnalysis, MapScriptCommand, MapScriptEntityState,
};
use crate::game_abi::GameEngineBridge;

type Block = HashMap<String, String>;

/// A shared prop (crates, flag or mounted gun) follows either team at a contested
/// site. Team-specific models and brush hulls follow just their own variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConstructionGate {
    id: String,
    alternate: Option<String>,
    built: bool,
}

impl ConstructionGate {
    pub(crate) fn new(id: String, built: bool) -> Self {
        Self {
            id,
            alternate: None,
            built,
        }
    }

    pub(crate) fn visible(&self, objectives: &MapObjectives) -> bool {
        let Some(primary) = objectives.get(&self.id) else {
            return false;
        };
        let other_built = self
            .alternate
            .as_deref()
            .and_then(|id| objectives.get(id))
            .is_some_and(Objective::is_built);
        (primary.is_built() || other_built) == self.built
    }
}

/// Associations resolved at load time. No command strings are executed by the host.
#[derive(Debug, Default, Clone)]
pub(crate) struct BspBindings {
    pub spawn_flags: HashMap<String, String>,
    pub constructibles: HashMap<usize, String>,
    pub stationary_movers: HashSet<usize>,
    /// Mutually exclusive team variants sharing one trigger, in both directions.
    pub alternatives: HashMap<String, String>,
    pub visibility: HashMap<String, ConstructionGate>,
    /// Server-owned props explicitly shown at startup that never change visibility.
    pub fixed_models: HashSet<String>,
    pub removed: HashSet<String>,
    pub initially_hidden: HashSet<String>,
    pub defending_team: Option<EntityTeam>,
    pub win_objectives: Vec<String>,
}

fn inline_index(e: &Block) -> Option<usize> {
    e.get("model")?
        .strip_prefix('*')?
        .parse()
        .ok()
        .filter(|&i| i > 0)
}

/// Brush-only triggers often omit origin. Inline model bounds for these
/// triggers are already in BSP world coordinates.
pub(crate) fn locate_trigger(e: &mut Block, world: &dyn etgold_physics::CollisionWorld) {
    if matches!(
        class(e),
        "trigger_objective_info" | "trigger_flagonly_multiple" | "trigger_flagonly"
    ) && !e.contains_key("origin")
        && let Some(model) = inline_index(e)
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
            ) || (class(e) == "misc_gamemodel" && e.contains_key("targetname"))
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
        let bsp = translate(&mut blocks, &script, &map);
        let mut out = Self::from_blocks(blocks);
        out.native_hud = false;
        out.bsp = bsp;
        out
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

/// A prop can be shown once in setup and left in place across every rebuild
/// (e.g. the Oasis pump bases). Restrict this fallback to explicit startup
/// defaults with no alternate visibility states anywhere in the script.
fn fixed_model_targets(script: &MapScriptAnalysis) -> HashSet<String> {
    let mut visible = HashSet::new();
    let mut changing = HashSet::new();
    let mut startup = HashSet::new();
    for block in &script.blocks {
        for handler in &block.handlers {
            let spawn = handler.event.eq_ignore_ascii_case("spawn");
            for command in &handler.commands {
                match command {
                    MapScriptCommand::Trigger { block: name, event } if spawn => {
                        let source = if name.eq_ignore_ascii_case("self") {
                            &block.name
                        } else {
                            name
                        };
                        startup.insert((
                            source.to_ascii_lowercase(),
                            format!("trigger {event}").to_ascii_lowercase(),
                        ));
                    }
                    MapScriptCommand::SetState { target, state } => {
                        if *state != MapScriptEntityState::Default {
                            changing.insert(target.to_ascii_lowercase());
                        } else if spawn {
                            visible.insert(target.to_ascii_lowercase());
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    // The analyzer already resolved nested trigger calls with cycle and depth bounds.
    for transition in &script.transitions {
        let key = (
            transition.source_block.to_ascii_lowercase(),
            transition.source_event.to_ascii_lowercase(),
        );
        if startup.contains(&key) {
            for (target, state) in &transition.entity_states {
                if *state == MapScriptEntityState::Default {
                    visible.insert(target.to_ascii_lowercase());
                }
            }
        }
    }
    visible.retain(|key| !changing.contains(key));
    visible
}

fn initial_bindings(blocks: &[Block], script: &MapScriptAnalysis) -> BspBindings {
    let mut bindings = BspBindings {
        fixed_models: fixed_model_targets(script),
        defending_team: script.defending_team.map(|t| t.to_entity_team()),
        ..Default::default()
    };
    for (target, state) in &script.initial_states {
        let key = target.to_ascii_lowercase();
        if *state == MapScriptEntityState::Invisible {
            bindings.initially_hidden.insert(key);
        } else {
            bindings.initially_hidden.remove(&key);
        }
    }
    // A script_mover can just be a fixed part of the map (e.g. a window support).
    // Do not freeze movers with their own handlers or scripted visibility in place.
    let mut controlled: HashSet<_> = script
        .blocks
        .iter()
        .map(|b| b.name.to_ascii_lowercase())
        .collect();
    for block in &script.blocks {
        if block.handlers.iter().any(|h| {
            h.event.eq_ignore_ascii_case("spawn") && h.commands.contains(&MapScriptCommand::Remove)
        }) {
            bindings.removed.insert(block.name.to_ascii_lowercase());
        }
        for cmd in block.handlers.iter().flat_map(|h| &h.commands) {
            if let MapScriptCommand::SetState { target, .. }
            | MapScriptCommand::AlertEntity(target) = cmd
            {
                controlled.insert(target.to_ascii_lowercase());
            }
        }
    }
    for e in blocks
        .iter()
        .filter(|e| class(e) == "script_mover")
        .take(256)
    {
        if flags(e) & 1 == 0
            && !e.contains_key("model2")
            && !script.blocks.is_empty()
            && ["scriptname", "targetname"]
                .iter()
                .filter_map(|k| e.get(*k))
                .all(|n| !controlled.contains(&n.to_ascii_lowercase()))
            && let Some(model) = inline_index(e)
        {
            bindings.stationary_movers.insert(model);
        }
    }
    bindings
}

fn bind_construction(
    bindings: &mut BspBindings,
    script: &MapScriptAnalysis,
    obj: &Block,
    name: &str,
    id: &str,
) {
    if let Some(model) = inline_index(obj) {
        bindings.constructibles.insert(model, id.to_owned());
    }
    // START_BUILT objectives (e.g. Battery's generator) start with the completed
    // visuals. Their death handler describes the unbuilt state.
    let transition = |event: &str| {
        script.transitions.iter().find(|t| {
            t.source_block.eq_ignore_ascii_case(name) && t.source_event.eq_ignore_ascii_case(event)
        })
    };
    let Some(built) = transition("built final") else {
        return;
    };
    // Some command posts only set charge rates in setup. Their death / decay
    // handlers describe the closed model and the hidden team models instead.
    let mut initial = HashMap::new();
    let start_built = flags(obj) & 1 != 0;
    if !start_built {
        for cmd in script
            .blocks
            .iter()
            .filter(|block| block.name.eq_ignore_ascii_case(name))
            .flat_map(|block| &block.handlers)
            .filter(|handler| handler.event.eq_ignore_ascii_case("spawn"))
            .flat_map(|handler| &handler.commands)
        {
            if let MapScriptCommand::SetState { target, state } = cmd
                && target.len() <= 64
            {
                initial.insert(target.to_ascii_lowercase(), *state);
            }
        }
    }
    for event in ["decayed final", "death", "trigger setup"] {
        if start_built && event == "trigger setup" {
            continue;
        }
        if let Some(t) = transition(event) {
            for (key, state) in &t.entity_states {
                if key.len() <= 64 {
                    initial.insert(key.to_ascii_lowercase(), *state);
                }
            }
        }
    }
    // Native construction has a single completion. Include materials removed
    // by intermediate stages (Fueldump), with final commands taking precedence.
    let stages = script.transitions.iter().filter(|t| {
        t.source_block.eq_ignore_ascii_case(name)
            && t.source_event
                .to_ascii_lowercase()
                .starts_with("built stage")
    });
    let mut completed = std::collections::BTreeMap::new();
    for t in stages.chain(std::iter::once(built)) {
        for (key, state) in &t.entity_states {
            if key.len() <= 64 {
                completed.insert(key.to_ascii_lowercase(), *state);
            }
        }
    }
    for (key, state) in completed {
        if bindings.visibility.len() >= 512 && !bindings.visibility.contains_key(&key) {
            continue;
        }
        use MapScriptEntityState::{Default, Invisible};
        let visible = match (initial.get(&key), state) {
            (Some(Invisible), Default) => true,
            (Some(Default), Invisible) => false,
            _ => continue,
        };
        if let Some(gate) = bindings.visibility.get_mut(&key)
            && gate.built == visible
            && bindings.alternatives.get(id) == Some(&gate.id)
        {
            gate.alternate = Some(id.to_owned());
        } else {
            bindings
                .visibility
                .insert(key, ConstructionGate::new(id.to_owned(), visible));
        }
    }
}

fn bind_checkpoint(
    bindings: &mut BspBindings,
    script: &MapScriptAnalysis,
    flag: &mut Block,
    name: &str,
) {
    let explicit_target = flag.contains_key("target");
    let id = flag
        .entry("flag_id".into())
        .or_insert_with(|| name.to_owned());
    if explicit_target || id.len() > 48 || id.is_empty() {
        return;
    }
    // Battery enables the same spawn group from both capture handlers. Only bind
    // shared targets, so unrelated team-specific spawn changes remain untouched.
    let targets = |event: &str| -> HashSet<String> {
        script
            .transitions
            .iter()
            .filter(|t| {
                t.source_block.eq_ignore_ascii_case(name)
                    && t.source_event.eq_ignore_ascii_case(event)
            })
            .flat_map(|t| &t.entity_states)
            .filter(|(target, state)| *state == MapScriptEntityState::Default && target.len() <= 64)
            .map(|(target, _)| target.to_ascii_lowercase())
            .collect()
    };
    let axis = targets("trigger axis_capture");
    let allied = targets("trigger allied_capture");
    for key in axis.intersection(&allied) {
        if bindings.spawn_flags.len() < 256 {
            bindings.spawn_flags.insert(key.clone(), id.clone());
        }
    }
}

/// Keep the last target, plus its opposing variant when a single trigger
/// controls two team-specific constructions. Never pair an explosive with a build.
fn objective_targets(
    blocks: &[Block],
    removed: &HashSet<String>,
) -> HashMap<String, [Option<usize>; 2]> {
    let team = |e: &Block| match (class(e), flags(e) & 12) {
        ("func_constructible", 4) => Some(EntityTeam::Axis),
        ("func_constructible", 8) => Some(EntityTeam::Allies),
        _ => None,
    };
    let mut targets = HashMap::new();
    for (index, ent) in blocks.iter().enumerate() {
        if !matches!(class(ent), "func_constructible" | "func_explosive")
            || ent
                .get("scriptname")
                .is_some_and(|n| removed.contains(&n.to_ascii_lowercase()))
        {
            continue;
        }
        let Some(name) = ent.get("targetname").filter(|s| !s.is_empty()) else {
            continue;
        };
        let pair = targets
            .entry(name.to_ascii_lowercase())
            .or_insert([None; 2]);
        let other = team(ent).and_then(|owner| {
            pair.iter()
                .flatten()
                .copied()
                .find(|&i| team(&blocks[i]).is_some_and(|t| t != owner))
        });
        *pair = [Some(index), other];
    }
    targets
}

fn translate(blocks: &mut Vec<Block>, script: &MapScriptAnalysis, map: &str) -> BspBindings {
    let mut bindings = initial_bindings(blocks, script);
    let mut targets = objective_targets(blocks, &bindings.removed);
    let mut added = Vec::new();
    for ent in blocks.iter() {
        if class(ent) != "trigger_objective_info"
            || added.len() == MAX_OBJECTIVES
            || ent
                .get("scriptname")
                .is_some_and(|n| bindings.removed.contains(&n.to_ascii_lowercase()))
        {
            continue;
        }
        let Some(target) = ent.get("target") else {
            continue;
        };
        let Some(pair) = targets.remove(&target.to_ascii_lowercase()) else {
            continue;
        };
        if let [Some(a), Some(b)] = pair
            && added.len() + 2 <= MAX_OBJECTIVES
        {
            bindings
                .alternatives
                .insert(format!("bsp_{a}"), format!("bsp_{b}"));
            bindings
                .alternatives
                .insert(format!("bsp_{b}"), format!("bsp_{a}"));
        }
        for idx in pair.into_iter().flatten() {
            if added.len() == MAX_OBJECTIVES {
                break;
            }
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
            let id = format!("bsp_{idx}");
            let mut def = Block::from([
                ("classname".into(), "egw_objective".into()),
                ("objective_id".into(), id.clone()),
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
            if build {
                if flags(obj) & 1 != 0 {
                    def.insert("start_built".into(), "1".into());
                }
                bind_construction(&mut bindings, script, obj, name, &id);
            } else if map.eq_ignore_ascii_case("battery")
                && name.eq_ignore_ascii_case("guncontrols")
                && script.transitions.iter().any(|t| {
                    t.source_block.eq_ignore_ascii_case(name)
                        && t.source_event.eq_ignore_ascii_case("death")
                        && t.completed_objectives
                            .contains(&(crate::bots::BotTeam::Allies, 1))
                })
            {
                // Battery's gun_tracking -> checkgame ends the round. Never infer a win
                // from an arbitrary script's conditional trigger chain.
                bindings.win_objectives.push(id);
            }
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
            bind_checkpoint(&mut bindings, script, flag, &name);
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
    bindings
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
    for &(event, key) in keys {
        if let Some(text) = script
            .transitions
            .iter()
            .find(|t| {
                t.source_block.eq_ignore_ascii_case(name)
                    && t.source_event.eq_ignore_ascii_case(event)
            })
            .and_then(|t| t.announcements.first())
        {
            out.entry(key.into()).or_insert_with(|| text.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neutral_post_uses_reset_states_and_only_the_winning_teams_model() {
        let mut blocks = parse_entity_blocks(
            r#"
            { "classname" "func_constructible" "targetname" "post" "scriptname" "red" "spawnflags" "4" }
            { "classname" "func_constructible" "targetname" "post" "scriptname" "blue" "spawnflags" "8" }
            { "classname" "trigger_objective_info" "target" "post" "origin" "20 30 40" "spawnflags" "64" }
            "#,
        );
        let script = MapScriptAnalysis::parse(
            r#"
            red {
                trigger setup { wait 100 }
                built final {
                    setstate red_open default
                    setstate closed invisible
                }
                death {
                    setstate red_open invisible
                    setstate closed default
                }
            }
            blue {
                built final {
                    setstate blue_open default
                    setstate closed invisible
                }
                decayed final {
                    setstate blue_open invisible
                    setstate closed default
                }
            }
            "#,
        );
        let bsp = translate(&mut blocks, &script, "fixture");
        let mut map = MapObjectives::from_blocks(blocks);
        map.bsp = bsp;
        let check = |map: &MapObjectives, owner| {
            for (target, team) in [
                ("closed", EntityTeam::Neutral),
                ("red_open", EntityTeam::Axis),
                ("blue_open", EntityTeam::Allies),
            ] {
                assert_eq!(map.bsp.visibility[target].visible(map), team == owner);
            }
        };
        check(&map, EntityTeam::Neutral);
        let axis = (0..2)
            .find(|&i| map.builder_team(i) == EntityTeam::Axis)
            .unwrap();
        map.contribute_build(axis, EntityTeam::Axis, 500, 500)
            .unwrap();
        assert!(!map.can_build(1 - axis, EntityTeam::Allies));
        assert_eq!(map.decay_stale(40_000), [axis]);
        assert!(map.can_build(1 - axis, EntityTeam::Allies));
        for (team, opponent) in [
            (EntityTeam::Axis, EntityTeam::Allies),
            (EntityTeam::Allies, EntityTeam::Axis),
        ] {
            let i = (0..2).find(|&i| map.builder_team(i) == team).unwrap();
            map.contribute_build(i, team, 30_000, 70_000).unwrap();
            check(&map, team);
            assert!(!map.can_build(1 - i, opponent));
            assert_eq!(
                map.apply_blast(Vec3::new(20., 30., 40.), opponent, false),
                [i]
            );
            check(&map, EntityTeam::Neutral);
        }
    }

    #[test]
    fn staged_site_keeps_spawn_materials_until_completion() {
        let mut blocks = parse_entity_blocks(
            r#"
            { "classname" "func_constructible" "targetname" "bridge" "spawnflags" "8" }
            { "classname" "trigger_objective_info" "target" "bridge" "origin" "0 0 0" }
            "#,
        );
        let script = MapScriptAnalysis::parse(
            r#"
            bridge {
                spawn {
                    setstate bags default
                    setstate crates default
                }
                built stage1 { setstate bags invisible }
                built final { setstate crates invisible }
            }
            "#,
        );
        let bsp = translate(&mut blocks, &script, "fixture");
        let mut map = MapObjectives::from_blocks(blocks);
        for target in ["bags", "crates"] {
            assert!(bsp.visibility[target].visible(&map));
        }
        map.contribute_build(0, EntityTeam::Allies, 30_000, 30_000)
            .unwrap();
        for target in ["bags", "crates"] {
            assert!(!bsp.visibility[target].visible(&map));
        }
    }

    #[test]
    fn start_built_uses_death_for_the_rebuild_site() {
        let mut blocks = parse_entity_blocks(
            r#"
            { "classname" "func_constructible" "targetname" "power" "spawnflags" "5" }
            { "classname" "trigger_objective_info" "target" "power" "origin" "0 0 0" }
        "#,
        );
        let script = MapScriptAnalysis::parse(
            r#"
            power {
                death { setstate site default }
                built final { setstate site invisible }
            }
        "#,
        );
        let bsp = translate(&mut blocks, &script, "test");
        let mut objectives = MapObjectives::from_blocks(blocks);
        assert!(objectives.can_destroy(0, EntityTeam::Allies, false));
        assert_eq!(
            bsp.visibility.get("site"),
            Some(&ConstructionGate::new("bsp_0".to_owned(), false))
        );
        assert!(objectives.destroy(0, EntityTeam::Allies));
        assert!(objectives.can_build(0, EntityTeam::Axis));
    }

    #[test]
    fn battery_win_requires_the_final_objective_and_matching_map() {
        let entities = r#"
            { "classname" "func_explosive" "targetname" "guncontrols" "origin" "1 0 0" }
            { "classname" "trigger_objective_info" "target" "guncontrols" "spawnflags" "17" }
        "#;
        let script = MapScriptAnalysis::parse(
            r#"
            game_manager {
                spawn { wm_set_defending_team 0 }
                trigger finished { wm_objective_status 1 1 1 }
            }
            guncontrols { death { trigger game_manager finished } }
        "#,
        );
        let mut blocks = parse_entity_blocks(entities);
        let rules = translate(&mut blocks, &script, "battery");
        let mut objectives = MapObjectives::from_blocks(blocks);
        assert_eq!(rules.defending_team, Some(EntityTeam::Axis));
        assert_eq!(
            objectives.win_objective_winner(&rules.win_objectives, rules.defending_team),
            None
        );
        assert!(objectives.destroy(0, EntityTeam::Allies));
        assert_eq!(
            objectives.win_objective_winner(&rules.win_objectives, rules.defending_team),
            Some(EntityTeam::Allies)
        );
        let other = translate(&mut parse_entity_blocks(entities), &script, "other");
        assert!(other.win_objectives.is_empty());
    }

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
        translate(&mut blocks, &script, "test");
        let map = MapObjectives::from_blocks(blocks);
        assert!(map.can_build(0, EntityTeam::Allies));
        assert!(!map.can_build(0, EntityTeam::Axis));
        let def = &map.objectives()[0].def;
        assert_eq!(def.origin, Vec3::new(100.0, 20.0, 5.0));
        assert_eq!(def.announce_built.as_deref(), Some("Pump ready!"));
    }
}

//! Layer 1 zero-script W:ET `maps/<name>.script` parser and stage-chain analyzer (#221).
//!
//! Parses standard Wolfenstein: Enemy Territory map script blocks (`game_manager`, objective
//! entities, movers, constructibles) under strict CPU and memory bounds so unscripted custom
//! `.bsp` maps automatically infer:
//! - objective progression chains (`wm_set_main_objective`, `wm_objective_status`),
//! - defending team (`wm_set_defending_team`),
//! - automatic forward spawn shifts (`setautospawn`, `setstate <spawn> default|invisible`),
//! - goal/entity visibility locks (`setstate <target> default|invisible|underconstruction`), and
//! - cross-block `trigger <block> <event>` chains correlated with live `wm_announce` and
//!   [`BotTriggerEvent`] events.
//!
//! Pure Rust (Bevy-free), native id Tech 3 Z-up.

use std::collections::{HashMap, HashSet};

use etgold_cvar::strip_colors;

use super::configstrings::ClassicObjectiveStatus;
use super::events::BotTriggerEvent;
use crate::bots::path::BotTeam;

/// Maximum `.script` source size processed (512 KiB) so adversarial `.pk3` scripts cannot OOM.
pub const MAX_MAP_SCRIPT_BYTES: usize = 512 * 1024;
/// Maximum top-level script blocks parsed from one `.script` file.
pub const MAX_SCRIPT_BLOCKS: usize = 256;
/// Maximum event handlers parsed inside a single script block.
pub const MAX_HANDLERS_PER_BLOCK: usize = 64;
/// Maximum commands retained per event handler.
pub const MAX_COMMANDS_PER_HANDLER: usize = 256;
/// Maximum transitive `trigger <block> <event>` hop depth resolved per transition.
pub const MAX_TRIGGER_CHAIN_DEPTH: usize = 6;
/// Maximum distinct objective stages tracked in an inferred chain.
pub const MAX_INFERRED_STAGES: usize = 32;
/// Maximum brace nesting depth tolerated while skipping unknown inner blocks.
const MAX_BRACE_DEPTH: usize = 16;

/// Target visibility / construction state set by W:ET `setstate <target> <state>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MapScriptEntityState {
    /// Active / visible / solid (`default`).
    Default,
    /// Hidden / disabled / locked (`invisible`).
    Invisible,
    /// Constructible ghost / buildable crate (`underconstruction`).
    UnderConstruction,
}

impl MapScriptEntityState {
    /// Parse a W:ET `setstate` mode keyword (`default`, `invisible`, `underconstruction`).
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "default" => Some(Self::Default),
            "invisible" => Some(Self::Invisible),
            "underconstruction" => Some(Self::UnderConstruction),
            _ => None,
        }
    }
}

/// Structured command extracted from a W:ET `.script` event handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MapScriptCommand {
    /// `wm_set_defending_team <0=axis | 1=allies>`
    SetDefendingTeam(BotTeam),
    /// `wm_number_of_objectives <N>`
    SetNumObjectives(u8),
    /// `wm_set_main_objective <1-based obj_num> <0=axis | 1=allies>`
    SetMainObjective { objective_num: u8, team: BotTeam },
    /// `wm_objective_status <1-based obj_num> <0=axis | 1=allies> <0|1|2>`
    SetObjectiveStatus {
        objective_num: u8,
        team: BotTeam,
        status: ClassicObjectiveStatus,
    },
    /// `setautospawn "<spawn_description>" <0=axis | 1=allies>`
    SetAutoSpawn { spawn_name: String, team: BotTeam },
    /// `setstate <targetname> <default|invisible|underconstruction>`
    SetState {
        target: String,
        state: MapScriptEntityState,
    },
    /// `wm_announce "<text>"` or `wm_announce_icon <icon> "<text>"`
    Announce(String),
    /// `trigger <block_name> <event_name>`
    Trigger { block: String, event: String },
    /// `alertentity <targetname>`
    AlertEntity(String),
    /// Remove this entity (for example a prop belonging to a different game mode).
    Remove,
}

/// Single event handler inside a W:ET `.script` block (e.g. `spawn`, `death`, `built final`,
/// `trigger wall_destroyed`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapScriptHandler {
    pub event: String,
    pub commands: Vec<MapScriptCommand>,
}

/// Single top-level entity script block (`game_manager`, `oldcitywall`, `tank`, etc.).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapScriptBlock {
    pub name: String,
    pub handlers: Vec<MapScriptHandler>,
}

/// Transitive stage transition inferred from one non-`spawn` `.script` event handler and all
/// `trigger <block> <event>` calls reachable from it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InferredStageTransition {
    /// Script block owning the triggering event (e.g. `"oldcitywall"`, `"tank"`, `"game_manager"`).
    pub source_block: String,
    /// Normalized handler header (e.g. `"death"`, `"built final"`, `"trigger past_barrier1"`).
    pub source_event: String,
    /// Color-stripped announcements emitted during this transition.
    pub announcements: Vec<String>,
    /// `(team, objective_num)` updates from `wm_set_main_objective`.
    pub main_objectives: Vec<(BotTeam, u8)>,
    /// `(team, objective_num)` pairs marked [`ClassicObjectiveStatus::Complete`].
    pub completed_objectives: Vec<(BotTeam, u8)>,
    /// `(team, spawn_name)` shifts from `setautospawn`.
    pub auto_spawns: Vec<(BotTeam, String)>,
    /// `(target, state)` visibility transitions from `setstate`.
    pub entity_states: Vec<(String, MapScriptEntityState)>,
    /// Target names unlocked as probable spawn points (`setautospawn` or `setstate <sp> default`).
    pub unlocked_spawns: Vec<String>,
    /// Target names disabled as probable spawn points (`setstate <spawn> invisible`).
    pub locked_spawns: Vec<String>,
}

impl InferredStageTransition {
    /// Returns `true` when this transition carries at least one actionable gameplay effect.
    #[must_use]
    pub fn has_effects(&self) -> bool {
        !self.main_objectives.is_empty()
            || !self.completed_objectives.is_empty()
            || !self.auto_spawns.is_empty()
            || !self.entity_states.is_empty()
            || !self.announcements.is_empty()
    }
}

/// Complete zero-script stage progression analysis extracted from a W:ET `maps/<name>.script`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MapScriptAnalysis {
    /// Defending team declared by `wm_set_defending_team`.
    pub defending_team: Option<BotTeam>,
    /// Total objective count declared by `wm_number_of_objectives`.
    pub num_objectives: u8,
    /// Initial `wm_set_main_objective` per team (`[Axis, Allies]`).
    pub initial_main_objectives: [Option<u8>; 2],
    /// Initial `setautospawn` per team (`[Axis, Allies]`).
    pub initial_auto_spawns: [Option<String>; 2],
    /// Initial `setstate <target> <state>` calls collected from `spawn` handlers.
    pub initial_states: Vec<(String, MapScriptEntityState)>,
    /// Ordered list of distinct 1-based objective indices inferred across the map.
    pub objective_chain: Vec<u8>,
    /// All actionable non-`spawn` transitions with transitive `trigger` chains resolved.
    pub transitions: Vec<InferredStageTransition>,
    /// Raw parsed blocks retained for diagnostics and tooling.
    pub blocks: Vec<MapScriptBlock>,
}

impl MapScriptAnalysis {
    /// Parse and analyze a W:ET `maps/<name>.script` file under strict CPU/memory caps.
    ///
    /// Never panics on malformed, truncated, or adversarial community map scripts.
    #[must_use]
    pub fn parse(raw_script: &str) -> Self {
        let bounded = truncate_utf8(raw_script, MAX_MAP_SCRIPT_BYTES);
        let tokens = tokenize_script(bounded);
        let blocks = parse_blocks(&tokens);
        Self::analyze_blocks(blocks)
    }

    /// Look up the 0-based stage index corresponding to a 1-based W:ET objective number.
    #[must_use]
    pub fn stage_index_for_objective(&self, objective_num: u8) -> Option<u32> {
        self.objective_chain
            .iter()
            .position(|&obj| obj == objective_num)
            .map(|idx| idx as u32)
    }

    /// Find all inferred transitions triggered by a live [`BotTriggerEvent`].
    #[must_use]
    pub fn match_trigger_event(&self, event: &BotTriggerEvent) -> Vec<&InferredStageTransition> {
        match event {
            BotTriggerEvent::ObjectiveAnnouncement { clean_text, .. } => {
                let norm = normalize_match_text(clean_text);
                if norm.is_empty() {
                    return Vec::new();
                }
                self.transitions
                    .iter()
                    .filter(|tr| {
                        tr.announcements.iter().any(|ann| {
                            let ann_norm = normalize_match_text(ann);
                            !ann_norm.is_empty()
                                && (ann_norm == norm
                                    || norm.contains(&ann_norm)
                                    || ann_norm.contains(&norm))
                        })
                    })
                    .collect()
            }
            BotTriggerEvent::ObjectiveDestroyed { target_text, .. }
            | BotTriggerEvent::ConstructibleDestroyed { target_text, .. } => {
                self.match_event_by_keywords(target_text, &["death", "destroyed", "decayed"])
            }
            BotTriggerEvent::ConstructibleBuilt { target_text, .. } => {
                self.match_event_by_keywords(target_text, &["built"])
            }
            BotTriggerEvent::CheckpointCaptured {
                target_text, team, ..
            } => {
                let team_hint = match team {
                    Some(BotTeam::Axis) => "axis",
                    Some(BotTeam::Allies) => "allied",
                    _ => "",
                };
                let norm_target = normalize_match_text(target_text);
                self.transitions
                    .iter()
                    .filter(|tr| {
                        let ev_low = tr.source_event.to_ascii_lowercase();
                        let is_capture = ev_low.contains("capture") || ev_low.contains("flag");
                        if !is_capture {
                            return false;
                        }
                        if !team_hint.is_empty()
                            && (ev_low.contains("axis") || ev_low.contains("allied"))
                            && !ev_low.contains(team_hint)
                        {
                            return false;
                        }
                        announcement_or_block_matches(tr, &norm_target)
                    })
                    .collect()
            }
            BotTriggerEvent::FlagStolen { item_text, .. } => {
                self.match_event_by_keywords(item_text, &["stolen", "trigger"])
            }
            BotTriggerEvent::FlagCaptured { item_text, .. } => {
                self.match_event_by_keywords(item_text, &["secured", "captured", "trigger"])
            }
            BotTriggerEvent::FlagReturned { item_text, .. } => {
                self.match_event_by_keywords(item_text, &["returned", "trigger"])
            }
            BotTriggerEvent::MoverDamaged { target_text, .. } => {
                self.match_event_by_keywords(target_text, &["death", "damaged", "destroyed"])
            }
            BotTriggerEvent::MoverRepaired { target_text, .. } => {
                self.match_event_by_keywords(target_text, &["rebirth", "repaired", "built"])
            }
            _ => Vec::new(),
        }
    }

    /// Find the first inferred transition that sets `team`'s main objective to `objective_num`
    /// (used when live `CS_MAIN_AXIS_OBJECTIVE` / `CS_MAIN_ALLIES_OBJECTIVE` changes).
    #[must_use]
    pub fn transition_for_main_objective(
        &self,
        team: BotTeam,
        objective_num: u8,
    ) -> Option<&InferredStageTransition> {
        self.transitions.iter().find(|tr| {
            tr.main_objectives
                .iter()
                .any(|&(t, obj)| t == team && obj == objective_num)
        })
    }

    fn match_event_by_keywords(
        &self,
        target_text: &str,
        event_prefixes: &[&str],
    ) -> Vec<&InferredStageTransition> {
        let norm_target = normalize_match_text(target_text);
        if norm_target.is_empty() {
            return Vec::new();
        }
        self.transitions
            .iter()
            .filter(|tr| {
                let ev_low = tr.source_event.to_ascii_lowercase();
                let kind_ok = event_prefixes
                    .iter()
                    .any(|p| ev_low == *p || ev_low.starts_with(p) || ev_low.contains(p));
                kind_ok && announcement_or_block_matches(tr, &norm_target)
            })
            .collect()
    }

    fn analyze_blocks(blocks: Vec<MapScriptBlock>) -> Self {
        let mut analysis = Self {
            blocks,
            ..Self::default()
        };

        // Build fast `(block_lower, event_lower) -> (block_idx, handler_idx)` index for
        // transitive `trigger <block> <event>` resolution.
        let mut handler_index: HashMap<(String, String), (usize, usize)> = HashMap::new();
        for (bi, block) in analysis.blocks.iter().enumerate() {
            let b_low = block.name.to_ascii_lowercase();
            for (hi, handler) in block.handlers.iter().enumerate() {
                let e_low = handler.event.to_ascii_lowercase();
                handler_index
                    .entry((b_low.clone(), e_low))
                    .or_insert((bi, hi));
            }
        }

        // Pass 1: collect initial `spawn` setup (`game_manager` first, then other blocks).
        let mut block_order: Vec<usize> = (0..analysis.blocks.len()).collect();
        block_order.sort_by_key(|&bi| {
            if analysis.blocks[bi]
                .name
                .eq_ignore_ascii_case("game_manager")
            {
                0usize
            } else {
                1usize + bi
            }
        });

        for bi in &block_order {
            let block = &analysis.blocks[*bi];
            for handler in &block.handlers {
                if !handler.event.eq_ignore_ascii_case("spawn") {
                    continue;
                }
                for cmd in &handler.commands {
                    match cmd {
                        MapScriptCommand::SetDefendingTeam(team) => {
                            analysis.defending_team = Some(*team);
                        }
                        MapScriptCommand::SetNumObjectives(n) => {
                            analysis.num_objectives = *n;
                        }
                        MapScriptCommand::SetMainObjective {
                            objective_num,
                            team,
                        } => {
                            if let Some(slot) = team_slot(*team) {
                                analysis.initial_main_objectives[slot] = Some(*objective_num);
                            }
                            push_unique_objective(&mut analysis.objective_chain, *objective_num);
                        }
                        MapScriptCommand::SetAutoSpawn { spawn_name, team } => {
                            if let Some(slot) = team_slot(*team) {
                                analysis.initial_auto_spawns[slot] = Some(spawn_name.clone());
                            }
                        }
                        MapScriptCommand::SetState { target, state } => {
                            analysis.initial_states.push((target.clone(), *state));
                        }
                        _ => {}
                    }
                }
            }
        }

        // Pass 2: resolve every non-`spawn` handler transitively across `trigger` calls.
        let mut transitions = Vec::new();
        for (bi, block) in analysis.blocks.iter().enumerate() {
            for (hi, handler) in block.handlers.iter().enumerate() {
                if handler.event.eq_ignore_ascii_case("spawn") {
                    continue;
                }
                let mut tr = InferredStageTransition {
                    source_block: block.name.clone(),
                    source_event: handler.event.clone(),
                    ..InferredStageTransition::default()
                };
                let mut visited = HashSet::new();
                collect_transition_effects(
                    &analysis.blocks,
                    &handler_index,
                    bi,
                    hi,
                    0,
                    &mut visited,
                    &mut tr,
                );
                if tr.has_effects() {
                    for &(_, obj_num) in &tr.main_objectives {
                        push_unique_objective(&mut analysis.objective_chain, obj_num);
                    }
                    transitions.push(tr);
                }
            }
        }

        // If `wm_number_of_objectives` declared objectives not yet in the chain, pad remaining
        // sequential objective IDs so stage index lookup always succeeds cleanly.
        if analysis.num_objectives > 0 && analysis.objective_chain.is_empty() {
            let cap = usize::from(analysis.num_objectives).min(MAX_INFERRED_STAGES);
            for obj in 1..=(cap as u8) {
                analysis.objective_chain.push(obj);
            }
        }

        analysis.transitions = transitions;
        analysis
    }
}

fn collect_transition_effects(
    blocks: &[MapScriptBlock],
    index: &HashMap<(String, String), (usize, usize)>,
    block_idx: usize,
    handler_idx: usize,
    depth: usize,
    visited: &mut HashSet<(usize, usize)>,
    out: &mut InferredStageTransition,
) {
    if depth > MAX_TRIGGER_CHAIN_DEPTH || !visited.insert((block_idx, handler_idx)) {
        return;
    }
    let Some(handler) = blocks
        .get(block_idx)
        .and_then(|b| b.handlers.get(handler_idx))
    else {
        return;
    };

    for cmd in &handler.commands {
        match cmd {
            MapScriptCommand::SetMainObjective {
                objective_num,
                team,
            } => {
                if !out.main_objectives.contains(&(*team, *objective_num)) {
                    out.main_objectives.push((*team, *objective_num));
                }
            }
            MapScriptCommand::SetObjectiveStatus {
                objective_num,
                team,
                status,
            } => {
                if *status == ClassicObjectiveStatus::Complete
                    && !out.completed_objectives.contains(&(*team, *objective_num))
                {
                    out.completed_objectives.push((*team, *objective_num));
                }
            }
            MapScriptCommand::SetAutoSpawn { spawn_name, team } => {
                out.auto_spawns.push((*team, spawn_name.clone()));
                push_unique_str(&mut out.unlocked_spawns, spawn_name);
            }
            MapScriptCommand::SetState { target, state } => {
                out.entity_states.push((target.clone(), *state));
                if looks_like_spawn_target(target) {
                    match state {
                        MapScriptEntityState::Default => {
                            push_unique_str(&mut out.unlocked_spawns, target);
                        }
                        MapScriptEntityState::Invisible => {
                            push_unique_str(&mut out.locked_spawns, target);
                        }
                        MapScriptEntityState::UnderConstruction => {}
                    }
                }
            }
            MapScriptCommand::Announce(msg) => {
                let clean = strip_colors(msg).trim().to_owned();
                if !clean.is_empty() && !out.announcements.contains(&clean) {
                    out.announcements.push(clean);
                }
            }
            MapScriptCommand::Trigger { block, event } => {
                let b_key = if block.eq_ignore_ascii_case("self") {
                    blocks[block_idx].name.to_ascii_lowercase()
                } else {
                    block.to_ascii_lowercase()
                };
                let ev_plain = event.to_ascii_lowercase();
                let ev_prefixed = format!("trigger {ev_plain}");
                let target_pos = index
                    .get(&(b_key.clone(), ev_prefixed))
                    .or_else(|| index.get(&(b_key, ev_plain)))
                    .copied();
                if let Some((next_bi, next_hi)) = target_pos {
                    collect_transition_effects(
                        blocks,
                        index,
                        next_bi,
                        next_hi,
                        depth + 1,
                        visited,
                        out,
                    );
                }
            }
            MapScriptCommand::SetDefendingTeam(_)
            | MapScriptCommand::SetNumObjectives(_)
            | MapScriptCommand::Remove
            | MapScriptCommand::AlertEntity(_) => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ScriptTok {
    LBrace,
    RBrace,
    Newline,
    Word(String),
}

fn tokenize_script(input: &str) -> Vec<ScriptTok> {
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    let len = bytes.len();

    while i < len {
        let b = bytes[i];
        // Line comment `// ...`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment `/* ... */`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    out.push(ScriptTok::Newline);
                }
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        match b {
            b'\n' | b';' => {
                if out.last() != Some(&ScriptTok::Newline) {
                    out.push(ScriptTok::Newline);
                }
                i += 1;
            }
            b' ' | b'\t' | b'\r' => {
                i += 1;
            }
            b'{' => {
                out.push(ScriptTok::LBrace);
                i += 1;
            }
            b'}' => {
                out.push(ScriptTok::RBrace);
                i += 1;
            }
            b'"' => {
                i += 1;
                let start = i;
                while i < len && bytes[i] != b'"' && bytes[i] != b'\n' {
                    i += 1;
                }
                let text = input[start..i].to_owned();
                if i < len && bytes[i] == b'"' {
                    i += 1;
                }
                out.push(ScriptTok::Word(text));
            }
            _ => {
                let start = i;
                while i < len {
                    let c = bytes[i];
                    if matches!(c, b' ' | b'\t' | b'\r' | b'\n' | b'{' | b'}' | b';' | b'"') {
                        break;
                    }
                    if c == b'/' && i + 1 < len && matches!(bytes[i + 1], b'/' | b'*') {
                        break;
                    }
                    i += 1;
                }
                if i > start {
                    out.push(ScriptTok::Word(input[start..i].to_owned()));
                }
            }
        }
    }

    out
}

fn parse_blocks(tokens: &[ScriptTok]) -> Vec<MapScriptBlock> {
    let mut blocks = Vec::new();
    let mut i = 0usize;

    while i < tokens.len() && blocks.len() < MAX_SCRIPT_BLOCKS {
        skip_newlines(tokens, &mut i);
        let Some(ScriptTok::Word(block_name)) = tokens.get(i) else {
            i += 1;
            continue;
        };
        i += 1;
        skip_newlines(tokens, &mut i);
        if tokens.get(i) != Some(&ScriptTok::LBrace) {
            continue;
        }
        i += 1; // consume '{'

        let mut handlers = Vec::new();
        while i < tokens.len() {
            skip_newlines(tokens, &mut i);
            match tokens.get(i) {
                Some(ScriptTok::RBrace) => {
                    i += 1;
                    break;
                }
                Some(ScriptTok::Word(_)) => {
                    let mut header_words = Vec::new();
                    while let Some(ScriptTok::Word(w)) = tokens.get(i) {
                        header_words.push(w.as_str());
                        i += 1;
                    }
                    skip_newlines(tokens, &mut i);
                    if tokens.get(i) != Some(&ScriptTok::LBrace) {
                        continue;
                    }
                    i += 1; // consume handler '{'
                    let event = header_words.join(" ");
                    let commands = parse_handler_commands(tokens, &mut i);
                    if handlers.len() < MAX_HANDLERS_PER_BLOCK && !event.is_empty() {
                        handlers.push(MapScriptHandler { event, commands });
                    }
                }
                Some(ScriptTok::LBrace) => {
                    // Stray unnamed block: skip safely.
                    i += 1;
                    skip_balanced_braces(tokens, &mut i);
                }
                Some(ScriptTok::Newline) => {
                    i += 1;
                }
                None => break,
            }
        }

        blocks.push(MapScriptBlock {
            name: block_name.clone(),
            handlers,
        });
    }

    blocks
}

fn parse_handler_commands(tokens: &[ScriptTok], i: &mut usize) -> Vec<MapScriptCommand> {
    let mut commands = Vec::new();
    let mut line_words: Vec<&str> = Vec::new();

    while *i < tokens.len() {
        match &tokens[*i] {
            ScriptTok::RBrace => {
                *i += 1;
                flush_command(&line_words, &mut commands);
                break;
            }
            ScriptTok::LBrace => {
                *i += 1;
                line_words.clear();
                skip_balanced_braces(tokens, i);
            }
            ScriptTok::Newline => {
                *i += 1;
                flush_command(&line_words, &mut commands);
                line_words.clear();
            }
            ScriptTok::Word(w) => {
                line_words.push(w.as_str());
                *i += 1;
            }
        }
    }

    commands
}

fn skip_balanced_braces(tokens: &[ScriptTok], i: &mut usize) {
    let mut depth = 1usize;
    while *i < tokens.len() && depth > 0 {
        match tokens[*i] {
            ScriptTok::LBrace => depth = (depth + 1).min(MAX_BRACE_DEPTH),
            ScriptTok::RBrace => depth -= 1,
            _ => {}
        }
        *i += 1;
    }
}

fn skip_newlines(tokens: &[ScriptTok], i: &mut usize) {
    while matches!(tokens.get(*i), Some(ScriptTok::Newline)) {
        *i += 1;
    }
}

fn flush_command(words: &[&str], out: &mut Vec<MapScriptCommand>) {
    if words.is_empty() || out.len() >= MAX_COMMANDS_PER_HANDLER {
        return;
    }
    if let Some(parsed) = parse_script_command(words) {
        out.push(parsed);
    }
}

fn parse_script_command(words: &[&str]) -> Option<MapScriptCommand> {
    let op = words[0].to_ascii_lowercase();
    match op.as_str() {
        "wm_set_defending_team" if words.len() >= 2 => {
            parse_et_script_team(words[1]).map(MapScriptCommand::SetDefendingTeam)
        }
        "wm_number_of_objectives" if words.len() >= 2 => words[1]
            .parse::<i32>()
            .ok()
            .filter(|&n| n > 0)
            .map(|n| MapScriptCommand::SetNumObjectives(n.min(i32::from(u8::MAX)) as u8)),
        "wm_set_main_objective" if words.len() >= 3 => {
            let obj = words[1]
                .parse::<i32>()
                .ok()
                .filter(|n| (1..=i32::from(u8::MAX)).contains(n))?;
            let team = parse_et_script_team(words[2])?;
            Some(MapScriptCommand::SetMainObjective {
                objective_num: obj as u8,
                team,
            })
        }
        "wm_objective_status" if words.len() >= 4 => {
            let obj = words[1]
                .parse::<i32>()
                .ok()
                .filter(|n| (1..=i32::from(u8::MAX)).contains(n))?;
            let team = parse_et_script_team(words[2])?;
            let status_raw = words[3].parse::<i32>().ok()?;
            Some(MapScriptCommand::SetObjectiveStatus {
                objective_num: obj as u8,
                team,
                status: ClassicObjectiveStatus::from_i32(status_raw),
            })
        }
        "setautospawn" if words.len() >= 3 => {
            let spawn_name = words[1].trim();
            let team = parse_et_script_team(words[2])?;
            (!spawn_name.is_empty()).then(|| MapScriptCommand::SetAutoSpawn {
                spawn_name: spawn_name.to_owned(),
                team,
            })
        }
        "setstate" if words.len() >= 3 => {
            let target = words[1].trim();
            let state = MapScriptEntityState::parse(words[2])?;
            (!target.is_empty()).then(|| MapScriptCommand::SetState {
                target: target.to_owned(),
                state,
            })
        }
        "wm_announce" if words.len() >= 2 => {
            let msg = words[1..].join(" ");
            let clean = msg.trim();
            (!clean.is_empty()).then(|| MapScriptCommand::Announce(clean.to_owned()))
        }
        "wm_announce_icon" if words.len() >= 3 => {
            let msg = words[2..].join(" ");
            let clean = msg.trim();
            (!clean.is_empty()).then(|| MapScriptCommand::Announce(clean.to_owned()))
        }
        "trigger" if words.len() >= 3 => Some(MapScriptCommand::Trigger {
            block: words[1].trim().to_owned(),
            event: words[2..].join(" "),
        }),
        "remove" => Some(MapScriptCommand::Remove),
        "alertentity" if words.len() >= 2 => {
            Some(MapScriptCommand::AlertEntity(words[1].trim().to_owned()))
        }
        _ => None,
    }
}

/// W:ET `.script` team convention (`0 = Axis`, `1 = Allies`; also accepts `"axis"` / `"allies"`).
fn parse_et_script_team(token: &str) -> Option<BotTeam> {
    match token.trim().to_ascii_lowercase().as_str() {
        "0" | "axis" | "r" => Some(BotTeam::Axis),
        "1" | "allies" | "allied" | "b" => Some(BotTeam::Allies),
        _ => None,
    }
}

#[inline]
const fn team_slot(team: BotTeam) -> Option<usize> {
    match team {
        BotTeam::Axis => Some(0),
        BotTeam::Allies => Some(1),
        BotTeam::Spectator => None,
    }
}

fn push_unique_objective(chain: &mut Vec<u8>, obj_num: u8) {
    if obj_num > 0 && chain.len() < MAX_INFERRED_STAGES && !chain.contains(&obj_num) {
        chain.push(obj_num);
    }
}

fn push_unique_str(list: &mut Vec<String>, item: &str) {
    if !list
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(item))
    {
        list.push(item.to_owned());
    }
}

fn looks_like_spawn_target(target: &str) -> bool {
    let low = target.to_ascii_lowercase();
    low.contains("spawn")
        || low.contains("wobj")
        || low.contains("bunker")
        || low.contains("depot")
        || low.contains("garrison")
        || low.contains("hut")
        || low.contains("camp")
        || low.contains("flag")
}

fn announcement_or_block_matches(tr: &InferredStageTransition, norm_target: &str) -> bool {
    let block_norm = normalize_match_text(&tr.source_block);
    if !block_norm.is_empty()
        && block_norm != "game manager"
        && (norm_target.contains(&block_norm) || block_norm.contains(norm_target))
    {
        return true;
    }
    tr.announcements.iter().any(|ann| {
        let ann_norm = normalize_match_text(ann);
        !ann_norm.is_empty() && (ann_norm.contains(norm_target) || norm_target.contains(&ann_norm))
    })
}

/// Normalize color-coded announcement or entity names for fuzzy case-insensitive matching.
#[must_use]
pub(super) fn normalize_match_text(raw: &str) -> String {
    let stripped = strip_colors(raw);
    let mut out = String::with_capacity(stripped.len());
    let mut prev_space = true;
    for ch in stripped.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_owned()
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bots::classic_modes::events::ServerCommandChannel;

    const SAMPLE_GOLDRUSH_LIKE_SCRIPT: &str = r#"
// Sample multi-stage Goldrush/Oasis hybrid W:ET map script
game_manager
{
    spawn
    {
        wm_set_defending_team 0
        wm_number_of_objectives 4
        wm_set_main_objective 1 0
        wm_set_main_objective 1 1
        setautospawn "Allied Courtyard" 1
        setautospawn "Axis Depot" 0
        setstate bank_doors_toi invisible
        setstate truck_barrier_1 underconstruction
        setstate tank_depot_wobj invisible
    }

    trigger tank_past_barrier1
    {
        wm_objective_status 2 1 1
        wm_set_main_objective 3 0
        wm_set_main_objective 3 1
        setautospawn "Tank Depot" 1
        setstate tank_depot_wobj default
        setstate bank_doors_toi default
        wm_announce "The Tank is past the first barrier!"
    }
}

old_city_wall
{
    spawn
    {
        wait 200
    }

    death
    {
        wm_announce "^3Allies have breached the Old City wall!"
        wm_objective_status 1 1 1
        wm_set_main_objective 2 0
        wm_set_main_objective 2 1
        setautospawn "Old City" 1
        setstate old_city_spawns default
        setstate tank_barrier_1 default
    }
}

tank
{
    trigger at_barrier1
    {
        trigger game_manager tank_past_barrier1
    }
}
"#;

    #[test]
    fn parses_multi_stage_wet_script_objective_chains_spawns_and_transitive_triggers() {
        let analysis = MapScriptAnalysis::parse(SAMPLE_GOLDRUSH_LIKE_SCRIPT);
        assert_eq!(analysis.defending_team, Some(BotTeam::Axis));
        assert_eq!(analysis.num_objectives, 4);
        assert_eq!(analysis.initial_main_objectives, [Some(1), Some(1)]);
        assert_eq!(
            analysis.initial_auto_spawns,
            [
                Some("Axis Depot".to_owned()),
                Some("Allied Courtyard".to_owned())
            ]
        );
        assert!(
            analysis
                .initial_states
                .contains(&("bank_doors_toi".to_owned(), MapScriptEntityState::Invisible))
        );
        assert!(analysis.initial_states.contains(&(
            "truck_barrier_1".to_owned(),
            MapScriptEntityState::UnderConstruction
        )));

        // Objective chain inferred in script progression order: 1 -> 3 / 2.
        assert_eq!(analysis.stage_index_for_objective(1), Some(0));
        assert!(analysis.objective_chain.contains(&2));
        assert!(analysis.objective_chain.contains(&3));

        // Live announcement matches `old_city_wall::death`.
        let wall_ev = BotTriggerEvent::ObjectiveAnnouncement {
            channel: ServerCommandChannel::WmAnnounce,
            raw_text: "^3Allies have breached the Old City wall!".to_owned(),
            clean_text: "Allies have breached the Old City wall!".to_owned(),
            level_time_ms: 45_000,
        };
        let matched = analysis.match_trigger_event(&wall_ev);
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].source_block, "old_city_wall");
        assert!(matched[0].main_objectives.contains(&(BotTeam::Allies, 2)));
        assert!(
            matched[0]
                .auto_spawns
                .contains(&(BotTeam::Allies, "Old City".to_owned()))
        );
        assert!(
            matched[0]
                .unlocked_spawns
                .iter()
                .any(|s| s == "old_city_spawns")
        );

        // Transitive `tank::trigger at_barrier1 -> trigger game_manager tank_past_barrier1`
        // resolves `bank_doors_toi default` and `setautospawn "Tank Depot" 1`.
        let tank_tr = analysis
            .transitions
            .iter()
            .find(|t| t.source_block == "tank")
            .expect("transitive tank transition");
        assert!(tank_tr.main_objectives.contains(&(BotTeam::Allies, 3)));
        assert!(
            tank_tr
                .auto_spawns
                .contains(&(BotTeam::Allies, "Tank Depot".to_owned()))
        );
        assert!(
            tank_tr
                .entity_states
                .contains(&("bank_doors_toi".to_owned(), MapScriptEntityState::Default))
        );
    }

    #[test]
    fn cyclic_triggers_and_malformed_scripts_never_panic_or_loop() {
        let evil = r#"
a {
    trigger loop_a {
        wm_announce "ping"
        trigger b loop_b
    }
}
b {
    trigger loop_b {
        wm_announce "pong"
        trigger a loop_a
    }
}
broken_block { {{{{{{{{{{{{{{{{{{{{{{{{{{ "unterminated string
"#;
        let analysis = MapScriptAnalysis::parse(evil);
        assert!(analysis.transitions.len() >= 2);
        let a_tr = analysis
            .transitions
            .iter()
            .find(|t| t.source_block == "a")
            .expect("block a");
        assert!(a_tr.announcements.contains(&"ping".to_owned()));
        assert!(a_tr.announcements.contains(&"pong".to_owned()));
    }
}

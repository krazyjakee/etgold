//! Server world state: active [`CollisionWorld`], configstring table (`CS_*`), entity baselines,
//! and id Tech 3 entity lump token cursor (`G_GET_ENTITY_TOKEN`).

use std::collections::{BTreeMap, HashMap};

use etgold_bsp::EgwNavMesh;
use etgold_net::{EntityState, Gamestate, MAX_CONFIGSTRINGS};
use etgold_physics::{CollisionWorld, IbspCollisionWorld};

/// Server-side loaded map state shared between the network layer and the game host.
pub struct ServerWorld {
    /// Active map stem (e.g. `"oasis"`).
    pub map_name: String,
    /// Abstract collision world (IBSP v47 or ETGold World).
    collision: Box<dyn CollisionWorld>,
    /// Optional baked `ENAV1` tiled navigation mesh loaded from VFS for server bots (#156).
    navmesh: Option<EgwNavMesh>,
    /// Active configstrings (`0..MAX_CONFIGSTRINGS`).
    configstrings: BTreeMap<u16, String>,
    /// Entity baselines sent inside `svc_gamestate`.
    baselines: BTreeMap<u16, EntityState>,
    /// Pre-tokenized entity lump tokens for `G_GET_ENTITY_TOKEN`.
    entity_tokens: Vec<String>,
    /// Cursor into [`Self::entity_tokens`].
    entity_token_cursor: usize,
}

impl Default for ServerWorld {
    fn default() -> Self {
        Self::new("", Box::new(IbspCollisionWorld::empty()))
    }
}

impl ServerWorld {
    /// Construct a new [`ServerWorld`] backed by `collision`.
    #[must_use]
    pub fn new(map_name: impl Into<String>, collision: Box<dyn CollisionWorld>) -> Self {
        let entity_tokens = tokenize_entity_string(collision.entity_string());
        Self {
            map_name: map_name.into(),
            collision,
            navmesh: None,
            configstrings: BTreeMap::new(),
            baselines: BTreeMap::new(),
            entity_tokens,
            entity_token_cursor: 0,
        }
    }

    /// Replace the active map collision world, clearing navmesh, configstrings, baselines, and
    /// entity tokens.
    pub fn replace_map(&mut self, map_name: impl Into<String>, collision: Box<dyn CollisionWorld>) {
        self.map_name = map_name.into();
        self.entity_tokens = tokenize_entity_string(collision.entity_string());
        self.entity_token_cursor = 0;
        self.collision = collision;
        self.navmesh = None;
        self.configstrings.clear();
        self.baselines.clear();
    }

    /// Optional active `ENAV1` tiled navigation mesh for server-hosted bots (#156).
    #[must_use]
    pub fn navmesh(&self) -> Option<&EgwNavMesh> {
        self.navmesh.as_ref()
    }

    /// Install or clear the active `ENAV1` tiled navigation mesh for the loaded map (#156).
    pub fn set_navmesh(&mut self, navmesh: Option<EgwNavMesh>) {
        self.navmesh = navmesh;
    }

    /// Immutable reference to the active [`CollisionWorld`].
    #[must_use]
    pub fn collision(&self) -> &dyn CollisionWorld {
        self.collision.as_ref()
    }

    /// Mutable reference to the active [`CollisionWorld`].
    pub fn collision_mut(&mut self) -> &mut dyn CollisionWorld {
        self.collision.as_mut()
    }

    /// Update configstring `index` (`SV_SetConfigstring`).
    ///
    /// Returns `true` if the stored value changed. Out-of-range indices are ignored.
    pub fn set_configstring(&mut self, index: u16, value: &str) -> bool {
        if usize::from(index) >= MAX_CONFIGSTRINGS {
            return false;
        }
        if value.is_empty() {
            return self.configstrings.remove(&index).is_some();
        }
        if self.configstrings.get(&index).map(String::as_str) == Some(value) {
            return false;
        }
        self.configstrings.insert(index, value.to_owned());
        true
    }

    /// Read configstring `index` (empty string if unset).
    #[must_use]
    pub fn get_configstring(&self, index: u16) -> &str {
        self.configstrings
            .get(&index)
            .map(String::as_str)
            .unwrap_or("")
    }

    /// All populated configstrings.
    #[must_use]
    pub const fn configstrings(&self) -> &BTreeMap<u16, String> {
        &self.configstrings
    }

    /// Record an entity baseline for `svc_gamestate` delta compression.
    pub fn set_baseline(&mut self, entity_num: u16, state: EntityState) {
        self.baselines.insert(entity_num, state);
    }

    /// Populate static entity baselines from post-settle linked entities (`SV_CreateBaseline`).
    ///
    /// Replaces any previously stored baselines and returns the number of entries recorded.
    pub fn populate_baselines(&mut self, entities: &[EntityState]) -> usize {
        self.baselines.clear();
        for entity in entities {
            if let Ok(num) = u16::try_from(entity.number) {
                self.baselines.insert(num, *entity);
            }
        }
        self.baselines.len()
    }

    /// Remove all recorded entity baselines.
    pub fn clear_baselines(&mut self) {
        self.baselines.clear();
    }

    /// Look up a single recorded entity baseline by entity number.
    #[must_use]
    pub fn baseline(&self, entity_num: u16) -> Option<&EntityState> {
        self.baselines.get(&entity_num)
    }

    /// All populated entity baselines.
    #[must_use]
    pub const fn baselines(&self) -> &BTreeMap<u16, EntityState> {
        &self.baselines
    }

    /// Pop the next token from the map entity lump (`G_GET_ENTITY_TOKEN`).
    pub fn next_entity_token(&mut self) -> Option<String> {
        let tok = self.entity_tokens.get(self.entity_token_cursor)?.clone();
        self.entity_token_cursor += 1;
        Some(tok)
    }

    /// Reset the `G_GET_ENTITY_TOKEN` cursor back to the beginning.
    pub fn reset_entity_tokens(&mut self) {
        self.entity_token_cursor = 0;
    }

    /// Construct a [`Gamestate`] snapshot for `client_num`.
    #[must_use]
    pub fn build_gamestate(
        &self,
        client_num: i32,
        server_command_sequence: i32,
        checksum_feed: i32,
    ) -> Gamestate {
        Gamestate {
            server_command_sequence,
            configstrings: self.configstrings.clone(),
            baselines: self.baselines.clone(),
            client_num,
            checksum_feed,
        }
    }
}

/// Tokenize an id Tech 3 BSP entity lump string matching `COM_Parse` (handles `//` comments,
/// quoted strings, and unquoted whitespace-delimited tokens like `{` and `}`).
#[must_use]
pub fn tokenize_entity_string(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        // Skip whitespace and NULs.
        while i < len && (bytes[i].is_ascii_whitespace() || bytes[i] == 0) {
            i += 1;
        }
        if i >= len {
            break;
        }
        // Skip `//` line comments.
        if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Quoted token.
        if bytes[i] == b'"' {
            i += 1;
            let start = i;
            while i < len && bytes[i] != b'"' && bytes[i] != 0 {
                i += 1;
            }
            tokens.push(raw[start..i].to_owned());
            if i < len && bytes[i] == b'"' {
                i += 1;
            }
            continue;
        }
        // Unquoted token (splits cleanly before `"` or `//` comments).
        let start = i;
        while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != 0 && bytes[i] != b'"' {
            if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
                break;
            }
            i += 1;
        }
        tokens.push(raw[start..i].to_owned());
    }
    tokens
}

/// Parse an entity lump string into non-empty lowercase-keyed property maps.
#[must_use]
pub(crate) fn parse_entity_blocks(entity_string: &str) -> Vec<HashMap<String, String>> {
    etgold_bsp::parse_entities(entity_string)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|ent| {
            let map: HashMap<String, String> = ent
                .properties
                .into_iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), v))
                .collect();
            (!map.is_empty()).then_some(map)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_entity_string_handles_comments_and_quotes() {
        let src =
            "// header comment\n{\n\"classname\" \"worldspawn\"\n\"message\" \"Test Map\"\n}\n\0";
        let tokens = tokenize_entity_string(src);
        assert_eq!(
            tokens,
            vec!["{", "classname", "worldspawn", "message", "Test Map", "}"]
        );
    }

    #[test]
    fn tokenize_entity_string_splits_unquoted_tokens_before_quotes_and_comments() {
        let src = r#"{"classname""worldspawn"}//trailing
foo//inline comment
bar"baz" models/map/prop.md3//end"#;
        let tokens = tokenize_entity_string(src);
        assert_eq!(
            tokens,
            vec![
                "{",
                "classname",
                "worldspawn",
                "}",
                "foo",
                "bar",
                "baz",
                "models/map/prop.md3"
            ]
        );
    }

    #[test]
    fn configstrings_ignore_out_of_range_and_remove_empty() {
        let mut world = ServerWorld::default();
        assert!(world.set_configstring(0, "\\mapname\\oasis"));
        assert!(!world.set_configstring(0, "\\mapname\\oasis"));
        assert_eq!(world.get_configstring(0), "\\mapname\\oasis");
        assert!(world.set_configstring(0, ""));
        assert_eq!(world.get_configstring(0), "");
        assert!(!world.set_configstring(MAX_CONFIGSTRINGS as u16, "overflow"));
    }

    #[test]
    fn populate_baselines_replaces_entries_and_populates_gamestate() {
        let mut world = ServerWorld::default();
        let stale = EntityState {
            number: 99,
            modelindex: 7,
            ..Default::default()
        };
        world.set_baseline(99, stale);

        let e1 = EntityState {
            number: 64,
            modelindex: 2,
            ..Default::default()
        };
        let e2 = EntityState {
            number: 120,
            modelindex: 5,
            ..Default::default()
        };
        let negative = EntityState {
            number: -1,
            modelindex: 3,
            ..Default::default()
        };

        let count = world.populate_baselines(&[e1, e2, negative]);
        assert_eq!(count, 2);
        assert!(world.baseline(99).is_none());
        assert_eq!(world.baseline(64).map(|e| e.modelindex), Some(2));
        assert_eq!(world.baseline(120).map(|e| e.modelindex), Some(5));

        let gs = world.build_gamestate(0, 1, 42);
        assert_eq!(gs.baselines.len(), 2);
        assert!(gs.baselines.contains_key(&64));
        assert!(gs.baselines.contains_key(&120));

        world.clear_baselines();
        assert!(world.baselines().is_empty());
    }
}

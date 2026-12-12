//! Teams, classes and the Limbo / scoreboard / fireteam view-models.

use super::*;

/// W:ET match team.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Team {
    /// Axis team.
    Axis,
    /// Allied team.
    Allies,
    /// Unassigned / Spectator.
    #[default]
    Spectator,
}

impl Team {
    /// Display name of the team.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Axis => tr_noop("Axis"),
            Self::Allies => tr_noop("Allies"),
            Self::Spectator => tr_noop("Spectator"),
        }
    }
}

/// The five classic Wolfenstein: Enemy Territory playable classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PlayerClass {
    /// Heavy weapons specialist.
    #[default]
    Soldier,
    /// Combat healer & reviver.
    Medic,
    /// Demolition, construction & landmines.
    Engineer,
    /// Ammo resupply, artillery & airstrikes.
    FieldOps,
    /// Recon, disguise, satchel & silenced rifles.
    CovertOps,
}

impl PlayerClass {
    /// All five playable classes in canonical Limbo order.
    pub const ALL: [Self; 5] = [
        Self::Soldier,
        Self::Medic,
        Self::Engineer,
        Self::FieldOps,
        Self::CovertOps,
    ];

    /// Canonical W:ET `playerType` / [`Self::ALL`] index (`0..5`: Soldier..CovertOps).
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Soldier => 0,
            Self::Medic => 1,
            Self::Engineer => 2,
            Self::FieldOps => 3,
            Self::CovertOps => 4,
        }
    }

    /// Display name.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Soldier => tr_noop("Soldier"),
            Self::Medic => tr_noop("Medic"),
            Self::Engineer => tr_noop("Engineer"),
            Self::FieldOps => tr_noop("Field Ops"),
            Self::CovertOps => tr_noop("Covert Ops"),
        }
    }

    /// Compact 3-letter HUD / scoreboard / fireteam badge code.
    #[must_use]
    pub const fn short_code(self) -> &'static str {
        match self {
            Self::Soldier => "SOL",
            Self::Medic => "MED",
            Self::Engineer => "ENG",
            Self::FieldOps => "FOP",
            Self::CovertOps => "COV",
        }
    }

    /// Tactical role summary shown in Limbo.
    #[must_use]
    pub const fn role_summary(self) -> &'static str {
        match self {
            Self::Soldier => tr_noop("Heavy weapons: MG42, Panzerfaust, Mortar, Flamethrower."),
            Self::Medic => tr_noop("Revive fallen teammates with syringe and drop health packs."),
            Self::Engineer => {
                tr_noop("Construct objectives, plant/defuse dynamite, arm landmines.")
            }
            Self::FieldOps => tr_noop("Distribute ammo packs and call artillery or airstrikes."),
            Self::CovertOps => tr_noop("Steal uniforms, plant satchels, snipe & deploy smoke."),
        }
    }

    /// Available primary weapons for this class and team in vanilla `etmain`.
    #[must_use]
    pub fn primary_weapons(self, team: Team) -> &'static [&'static str] {
        self.primary_weapons_in(team, ServerGame::Etmain)
    }

    /// Available primary weapons for this class and team in `game`'s `bg_classes.c` tables
    /// (`classPrimaryWeapons`). Both tables list the same slots in the same order.
    #[must_use]
    pub fn primary_weapons_in(self, team: Team, game: ServerGame) -> &'static [&'static str] {
        match (game, self, team) {
            // No Quarter (`nq` `bg_classes.c`): BAR, StG 44, M97 Shotgun, Venom, Browning,
            // Bazooka, Granatwerfer, MP 34; Allied Covert Ops gets BAR instead of FG42.
            (ServerGame::NoQuarter, Self::Soldier, Team::Axis) => &[
                "StG 44",
                "Mobile MG42",
                "Flamethrower",
                "Panzerfaust",
                "Granatwerfer",
                "Venom",
            ],
            (ServerGame::NoQuarter, Self::Soldier, _) => &[
                "BAR",
                "Mobile Browning",
                "Flamethrower",
                "Bazooka",
                "Mortar",
                "Venom",
            ],
            (ServerGame::NoQuarter, Self::Engineer, Team::Axis) => {
                &["MP40", "K43 Rifle Grenade", "M97 Shotgun"]
            }
            (ServerGame::NoQuarter, Self::Engineer, _) => {
                &["Thompson", "M1 Garand Rifle Grenade", "M97 Shotgun"]
            }
            (ServerGame::NoQuarter, Self::FieldOps, Team::Axis) => &["MP40", "M97 Shotgun"],
            (ServerGame::NoQuarter, Self::FieldOps, _) => &["Thompson", "M97 Shotgun"],
            (ServerGame::NoQuarter, Self::CovertOps, Team::Axis) => {
                &["MP 34", "FG42", "K43 Scoped"]
            }
            (ServerGame::NoQuarter, Self::CovertOps, _) => &["Sten", "BAR", "M1 Garand Scoped"],
            // ET:Legacy `legacy`: WP_MORTAR2, WP_MOBILE_BROWNING, WP_BAZOOKA and WP_MP34.
            (ServerGame::Legacy, Self::Soldier, Team::Axis) => &[
                "MP40",
                "Mobile MG42",
                "Flamethrower",
                "Panzerfaust",
                "Granatwerfer",
            ],
            (ServerGame::Legacy, Self::Soldier, _) => &[
                "Thompson",
                "Mobile Browning",
                "Flamethrower",
                "Bazooka",
                "Mortar",
            ],
            (ServerGame::Legacy, Self::CovertOps, Team::Axis) => &["MP 34", "FG42", "K43 Scoped"],
            (_, class, team) => class.vanilla_primary_weapons(team),
        }
    }

    /// Vanilla `etmain` primary weapon labels.
    const fn vanilla_primary_weapons(self, team: Team) -> &'static [&'static str] {
        match (self, team) {
            (Self::Soldier, Team::Axis) => &[
                "MP40",
                "Mobile MG42",
                "Flamethrower",
                "Panzerfaust",
                "Mortar",
            ],
            (Self::Soldier, _) => &[
                "Thompson",
                "Mobile MG42",
                "Flamethrower",
                "Panzerfaust",
                "Mortar",
            ],
            (Self::Medic, Team::Axis) => &["MP40"],
            (Self::Medic, _) => &["Thompson"],
            (Self::Engineer, Team::Axis) => &["MP40", "K43 Rifle Grenade"],
            (Self::Engineer, _) => &["Thompson", "M1 Garand Rifle Grenade"],
            (Self::FieldOps, Team::Axis) => &["MP40"],
            (Self::FieldOps, _) => &["Thompson"],
            (Self::CovertOps, Team::Axis) => &["Sten", "FG42", "K43 Scoped"],
            (Self::CovertOps, _) => &["Sten", "FG42", "M1 Garand Scoped"],
        }
    }
}

/// Game module a server runs, which selects its class weapon tables (`bg_classes.c`).
///
/// The same [`etgold_cgame::GameProfile`] the cgame detects from the server's `gamename`
/// (`CS_SERVERINFO`, set by the game module itself), falling back to `fs_game`, and uses for
/// weapon numbering, stats layout, weapon tables and pmove rules.
pub use etgold_cgame::GameProfile as ServerGame;

/// Interactive spawn point pin rendered on the Limbo Command Map.
#[derive(Debug, Clone, PartialEq)]
pub struct SpawnPointPin {
    /// Server spawn point ID (`setspawnpt <id>`).
    pub id: u32,
    /// Display name (e.g. `"Allied Old City"`, `"Axis Garrison"`).
    pub name: String,
    /// Normalized map coordinate `(0.0..=1.0, 0.0..=1.0)`.
    pub norm_pos: [f32; 2],
    /// Owning team of this spawn point.
    pub team: Team,
}

/// Kind of tactical marker drawn on the Command Map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapMarkerKind {
    /// Primary or secondary map objective.
    Objective,
    /// Teammate position.
    Teammate,
    /// Local player position.
    LocalPlayer,
    /// Active dynamite / satchel / artillery alert.
    Hazard,
}

/// Tactical marker overlaid on the Limbo Command Map.
#[derive(Debug, Clone, PartialEq)]
pub struct MapMarker {
    /// Marker display label / tooltip.
    pub label: String,
    /// Normalized map coordinate `(0.0..=1.0, 0.0..=1.0)`.
    pub norm_pos: [f32; 2],
    /// Marker category.
    pub kind: MapMarkerKind,
    /// Optional owning team.
    pub team: Team,
}

/// Decoupled Limbo menu & Command Map view-model.
#[derive(Resource, Debug, Clone)]
pub struct LimboViewModel {
    /// Currently selected team in Limbo.
    pub selected_team: Team,
    /// Currently selected class in Limbo.
    pub selected_class: PlayerClass,
    /// Currently selected primary weapon name.
    pub selected_weapon: String,
    /// Selected secondary weapon (`cgs.ccSelectedSecondaryWeapon`, internal numbering);
    /// [`etgold_cgame::WeaponId::None`] picks the best one the skills allow.
    pub selected_secondary: etgold_cgame::WeaponId,
    /// The secondary was picked by hand (`cgs.ccManuallySetSecondaryWeapon`).
    pub secondary_manually_set: bool,
    /// Server game whose class weapon tables the menu offers.
    pub server_game: ServerGame,
    /// Selected spawn point ID (`0` = default auto-spawn).
    pub selected_spawn_id: u32,
    /// Active map display name (e.g. `"goldrush"`, `"oasis"`).
    pub map_name: String,
    /// Mission briefing text shown in Limbo.
    pub map_briefing: String,
    /// Clickable spawn point pins on the Command Map.
    pub spawn_points: Vec<SpawnPointPin>,
    /// Live objectives and teammate markers on the Command Map.
    pub markers: Vec<MapMarker>,
}

impl Default for LimboViewModel {
    /// Empty command map; map name, briefing, spawns, and markers come from the live cgame.
    fn default() -> Self {
        Self {
            selected_team: Team::Allies,
            selected_class: PlayerClass::Soldier,
            selected_weapon: "Thompson".to_owned(),
            selected_secondary: etgold_cgame::WeaponId::None,
            secondary_manually_set: false,
            server_game: ServerGame::Etmain,
            selected_spawn_id: 0,
            map_name: String::new(),
            map_briefing: String::new(),
            spawn_points: Vec::new(),
            markers: Vec::new(),
        }
    }
}

impl LimboViewModel {
    /// Primary weapons offered for the selected team and class on [`Self::server_game`].
    #[must_use]
    pub fn primary_weapons(&self) -> &'static [&'static str] {
        self.selected_class
            .primary_weapons_in(self.selected_team, self.server_game)
    }

    /// Switches the weapon tables, keeping the selected slot (`Panzerfaust` -> `Bazooka`).
    pub fn set_server_game(&mut self, game: ServerGame) {
        if self.server_game == game {
            return;
        }
        let slot = self
            .primary_weapons()
            .iter()
            .position(|&w| w == self.selected_weapon);
        self.server_game = game;
        let weapons = self.primary_weapons();
        let pick = slot.and_then(|i| weapons.get(i)).or(weapons.first());
        if let Some(&weapon) = pick {
            self.selected_weapon = weapon.to_owned();
        }
    }
}

/// Player row in the match scoreboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoreboardPlayer {
    /// Player name (may contain Quake `^0`–`^z` color codes).
    pub name: String,
    /// Active player class.
    pub class: PlayerClass,
    /// Match / campaign XP.
    pub xp: i32,
    /// Match enemy kills.
    pub kills: i32,
    /// Match deaths.
    pub deaths: i32,
    /// Round-trip latency in milliseconds.
    pub ping_ms: u32,
    /// Ready status (warmup / tournament mode).
    pub ready: bool,
    /// Whether this entry is a server bot.
    pub is_bot: bool,
}

/// Decoupled Scoreboard view-model.
#[derive(Resource, Debug, Clone, Default)]
pub struct ScoreboardViewModel {
    /// Server hostname (Quake color codes supported).
    pub server_name: String,
    /// Current map name.
    pub map_name: String,
    /// Campaign name & stage (e.g. `"North Africa (Map 1/3)"`).
    pub campaign_name: String,
    /// Gametype label (e.g. `"Campaign"`, `"Stopwatch"`, `"Objective"`).
    pub gametype: String,
    /// Axis team score / wins.
    pub axis_score: i32,
    /// Allies team score / wins.
    pub allies_score: i32,
    /// Axis roster.
    pub axis_players: Vec<ScoreboardPlayer>,
    /// Allies roster.
    pub allies_players: Vec<ScoreboardPlayer>,
    /// Spectator names (Quake color codes supported).
    pub spectators: Vec<String>,
}

/// Single squadmate row in the Fireteam HUD overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FireteamMember {
    /// Player name (Quake color codes supported).
    pub name: String,
    /// Player class.
    pub class: PlayerClass,
    /// Current health points (`<= 0` indicates downed/dead).
    pub health: i32,
    /// Maximum health points.
    pub max_health: i32,
    /// Named map callout / sector (e.g. `"Old City"`, `"Oasis Pump"`).
    pub location: String,
    /// Whether this member is the fireteam leader.
    pub is_leader: bool,
}

/// Decoupled Fireteam squad view-model.
#[derive(Resource, Debug, Clone, Default)]
pub struct FireteamViewModel {
    /// Whether the local player currently belongs to a fireteam.
    pub in_fireteam: bool,
    /// Fireteam callsign (e.g. `"Alpha"`, `"Bravo"`).
    pub fireteam_name: String,
    /// Live squadmates in the fireteam.
    pub members: Vec<FireteamMember>,
}

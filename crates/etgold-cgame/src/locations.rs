//! Map coordinates (worldspawn `mapcoordsmins` / `mapcoordsmaxs`, `SP_worldspawn`), the
//! `BG_InitLocations` / `BG_GetLocationString` grid, and named map locations
//! (`maps/<map>_loc*.dat`, `CG_LoadLocations`) for `CG_BuildLocationString` (`cg_locations.c`).

use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};

use etgold_cvar::{atof, atoi};

/// `LOC_FTEAM`: show locations in the fireteam overlay.
pub const LOC_FTEAM: i32 = 1;
/// `LOC_VCHAT`: show locations in voice chats.
pub const LOC_VCHAT: i32 = 2;
/// `LOC_TCHAT`: show locations in team chats.
pub const LOC_TCHAT: i32 = 2;
/// `LOC_LANDMINES`: show landmine locations.
pub const LOC_LANDMINES: i32 = 4;
/// `LOC_KEEPUNKNOWN`: keep `"Unknown"` instead of the grid coordinates.
pub const LOC_KEEPUNKNOWN: i32 = 8;
/// `LOC_SHOWCOORDS`: append the grid coordinates.
pub const LOC_SHOWCOORDS: i32 = 16;
/// `LOC_SHOWDISTANCE`: show the distance instead of the name.
pub const LOC_SHOWDISTANCE: i32 = 32;
/// `cg_locations` default (`LOC_FTEAM | LOC_TCHAT`).
pub const DEFAULT_LOCATIONS_MODE: i32 = 3;

/// Worldspawn `mapcoordsmins` (top-left) / `mapcoordsmaxs` (bottom-right) in world XY.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MapCoords {
    /// Top-left world corner (`cg.mapcoordsMins`).
    pub mins: Vec2,
    /// Bottom-right world corner (`cg.mapcoordsMaxs`).
    pub maxs: Vec2,
}

impl Default for MapCoords {
    /// `CG_SpawnVector2D` defaults (`"-128 128"` / `"128 -128"`).
    fn default() -> Self {
        Self {
            mins: Vec2::new(-128.0, 128.0),
            maxs: Vec2::new(128.0, -128.0),
        }
    }
}

impl MapCoords {
    /// Rejects degenerate (zero-area) or non-finite coordinates.
    #[must_use]
    pub fn new(mins: Vec2, maxs: Vec2) -> Option<Self> {
        (mins.is_finite()
            && maxs.is_finite()
            && (maxs.x - mins.x).abs() > 1e-3
            && (maxs.y - mins.y).abs() > 1e-3)
            .then_some(Self { mins, maxs })
    }

    /// `cg.mapcoordsValid`: both worldspawn keys must be present (`"x y"`, `sscanf("%f %f")`)
    /// and span a non-degenerate area.
    #[must_use]
    pub fn from_worldspawn(mins: Option<&str>, maxs: Option<&str>) -> Option<Self> {
        Self::new(parse_vec2(mins?)?, parse_vec2(maxs?)?)
    }

    /// North-up square bounding box (20% margin) around `points`, for maps without mapcoords.
    #[must_use]
    pub fn from_points(points: impl IntoIterator<Item = Vec2>) -> Option<Self> {
        let (mut lo, mut hi) = (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN));
        let mut any = false;
        for p in points {
            if !p.is_finite() {
                continue;
            }
            lo = lo.min(p);
            hi = hi.max(p);
            any = true;
        }
        if !any {
            return None;
        }
        let half = ((hi - lo).max_element() * 1.2).max(512.0) * 0.5;
        let c = (lo + hi) * 0.5;
        Self::new(
            Vec2::new(c.x - half, c.y + half),
            Vec2::new(c.x + half, c.y - half),
        )
    }

    /// `cg.mapcoordsScale` (signed reciprocal extent).
    #[must_use]
    pub fn scale(&self) -> Vec2 {
        Vec2::ONE / (self.maxs - self.mins)
    }

    /// World XY → normalized map / texture coordinates (`0..1`, `v` down).
    #[must_use]
    pub fn world_to_norm(&self, p: Vec2) -> Vec2 {
        (p - self.mins) * self.scale()
    }

    /// `BG_InitLocations` grid for these coordinates.
    #[must_use]
    pub fn location_grid(&self) -> LocationGrid {
        LocationGrid::new(self)
    }
}

/// Parses `CG_SpawnVector2D` text (`"x y"`).
#[must_use]
pub fn parse_vec2(s: &str) -> Option<Vec2> {
    let mut it = s
        .split_whitespace()
        .map(|t| t.parse::<f32>().ok().filter(|v| v.is_finite()));
    Some(Vec2::new(it.next()??, it.next()??))
}

/// `BG_InitLocations` / `BG_GetLocationString` grid (`"B,3"` coordinates).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LocationGrid {
    /// `locInfo.gridStep`.
    pub step: Vec2,
    /// `locInfo.gridStartCoord`.
    pub start: Vec2,
}

impl LocationGrid {
    /// `BG_InitLocations`: 1200-unit cells, shrunk in 50-unit steps until the map spans at
    /// least 7 cells per axis (stops at 50 instead of dividing by zero on tiny maps).
    #[must_use]
    pub fn new(coords: &MapCoords) -> Self {
        let w = coords.maxs.x - coords.mins.x;
        let h = coords.mins.y - coords.maxs.y;
        let mut step = Vec2::splat(1200.0);
        while w / step.x < 7.0 && step.x > 50.0 {
            step.x -= 50.0;
        }
        while h / step.y < 7.0 && step.y > 50.0 {
            step.y -= 50.0;
        }
        let (fx, fy) = (w / step.x, h / step.y);
        Self {
            step,
            start: Vec2::new(
                coords.mins.x + 0.5 * ((fx - fx.trunc()) * step.x),
                coords.mins.y - 0.5 * ((fy - fy.trunc()) * step.y),
            ),
        }
    }

    /// `BG_GetLocationString`: `"<column letter>,<row>"`.
    #[must_use]
    pub fn cell(&self, x: f32, y: f32) -> String {
        let mut out = String::with_capacity(6);
        self.write_cell(&mut out, x, y);
        out
    }

    fn write_cell(&self, out: &mut String, x: f32, y: f32) {
        use std::fmt::Write as _;
        let col = (((x - self.start.x) / self.step.x) as i32).max(0);
        let row = (((self.start.y - y) / self.step.y) as i32).max(0);
        let letter = char::from(b'A'.saturating_add(col.min(57) as u8));
        let _ = write!(out, "{letter},{row}");
    }
}

impl Default for LocationGrid {
    fn default() -> Self {
        Self::new(&MapCoords::default())
    }
}

/// One named map area (`location_t`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MapLocation {
    /// World origin.
    pub origin: Vec3,
    /// Area name (may contain color codes).
    pub name: String,
}

/// Maximum location entries parsed from a `_loc*.dat` file (bounds `@`-repeat amplification).
const MAX_LOCATION_ENTRIES: usize = 4_096;

/// Maximum length in characters of a single location description.
const MAX_LOCATION_NAME_CHARS: usize = 256;

/// Parses an ET:Legacy `maps/<map>_loc*.dat` file (`CG_LoadLocations`): `x y z description`
/// lines, `//` and `/* */` comments at line starts, and `@` to repeat the previous name.
#[must_use]
pub fn parse_location_file(text: &str) -> Vec<MapLocation> {
    let mut out = Vec::new();
    let mut message = String::new();
    let mut in_block = false;
    for line in text.lines() {
        if out.len() >= MAX_LOCATION_ENTRIES {
            break;
        }
        if in_block {
            in_block = !line.contains("*/");
            continue;
        }
        if line.starts_with("//") || line.trim().is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("/*") {
            in_block = !rest.contains("*/");
            continue;
        }
        let mut parts = line.splitn(4, ' ');
        let mut coord = || parts.next().map_or(0, atoi);
        let (x, y, z) = (coord(), coord(), coord());
        let desc: String = parts
            .next()
            .unwrap_or("")
            .chars()
            .filter(|&c| c != '"')
            .take(MAX_LOCATION_NAME_CHARS)
            .collect();
        if desc != "@" {
            message = desc;
        }
        if (x != 0 || y != 0 || z != 0) && !message.is_empty() {
            out.push(MapLocation {
                origin: Vec3::new(x as f32, y as f32, z as f32),
                name: message.clone(),
            });
        }
    }
    out
}

/// Map coordinates, location grid and named locations of the current map, plus the
/// `cg_locations` mode used by [`Self::build_location_string`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MapLocations {
    /// Worldspawn map coordinates, `None` when the map lacks them (`!cg.mapcoordsValid`).
    pub coords: Option<MapCoords>,
    /// `BG_InitLocations` grid (from [`Self::coords`] or the worldspawn defaults).
    pub grid: LocationGrid,
    /// Named locations (`cgs.location`).
    pub locations: Vec<MapLocation>,
    /// `cg_locations` bit flags (`LOC_*`).
    pub mode: i32,
}

impl Default for MapLocations {
    fn default() -> Self {
        Self {
            coords: None,
            grid: LocationGrid::default(),
            locations: Vec::new(),
            mode: DEFAULT_LOCATIONS_MODE,
        }
    }
}

impl MapLocations {
    /// `SP_worldspawn`: map coordinates and the location grid.
    pub fn set_worldspawn(&mut self, mins: Option<&str>, maxs: Option<&str>) {
        self.coords = MapCoords::from_worldspawn(mins, maxs);
        self.grid = LocationGrid::new(&self.coords.unwrap_or_default());
    }

    /// Reads the BSP entity lump (one key / value iterator per entity, worldspawn first):
    /// worldspawn map coordinates, and the obsolete `target_location` entities (`message`,
    /// `origin`) as named locations until [`Self::set_location_file`] replaces them.
    pub fn load_map_entities<'a, E, P>(&mut self, entities: E)
    where
        E: IntoIterator<Item = P>,
        P: IntoIterator<Item = (&'a str, &'a str)>,
    {
        let mut worldspawn = None;
        self.locations.clear();
        for entity in entities {
            let (mut class, mut message, mut origin) = (None, None, None);
            let (mut mins, mut maxs) = (None, None);
            for (key, value) in entity {
                match key.to_ascii_lowercase().as_str() {
                    "classname" => class = Some(value),
                    "message" => message = Some(value),
                    "origin" => origin = Some(value),
                    "mapcoordsmins" => mins = Some(value),
                    "mapcoordsmaxs" => maxs = Some(value),
                    _ => {}
                }
            }
            match class.map(str::to_ascii_lowercase).as_deref() {
                Some("worldspawn") if worldspawn.is_none() => worldspawn = Some((mins, maxs)),
                Some("target_location") => {
                    let name = message.unwrap_or("").trim();
                    if !name.is_empty() {
                        let mut v = origin.unwrap_or("").split_whitespace().map(atof);
                        let mut c = || v.next().unwrap_or(0.0);
                        self.locations.push(MapLocation {
                            origin: Vec3::new(c(), c(), c()),
                            name: name.to_owned(),
                        });
                    }
                }
                _ => {}
            }
        }
        let (mins, maxs) = worldspawn.unwrap_or((None, None));
        self.set_worldspawn(mins, maxs);
    }

    /// `CG_LoadLocations`: replaces the named locations with a `maps/<map>_loc*.dat` file.
    pub fn set_location_file(&mut self, text: &str) {
        self.locations = parse_location_file(text);
    }

    /// `CG_GetLocation` (closest named location; the renderer PVS test is not applied).
    #[must_use]
    pub fn closest(&self, origin: Vec3) -> Option<&MapLocation> {
        self.locations.iter().min_by(|a, b| {
            origin
                .distance_squared(a.origin)
                .total_cmp(&origin.distance_squared(b.origin))
        })
    }

    /// `CG_GetLocationMsg`: closest location name, `"Unknown"` when none (or a 1-char name).
    #[must_use]
    pub fn location_msg(&self, origin: Vec3) -> &str {
        match self.closest(origin) {
            Some(loc) if loc.name.len() > 1 => &loc.name,
            _ => "Unknown",
        }
    }

    /// `CG_BuildLocationString(clientNum, origin, flag)` (with Quake color codes).
    /// `local` is `(cg.clientNum, cgs.clientinfo[cg.clientNum].location)` for
    /// `LOC_SHOWDISTANCE`. `cg_locationMaxChars` truncation is not applied.
    #[must_use]
    pub fn build_location_string(
        &self,
        client_num: i32,
        origin: Vec3,
        flag: i32,
        local: (i32, Vec3),
    ) -> String {
        use std::fmt::Write as _;

        if self.mode & flag == 0 {
            let mut s = String::with_capacity(8);
            s.push_str("^3");
            self.grid.write_cell(&mut s, origin.x, origin.y);
            return s;
        }
        if self.mode & LOC_SHOWDISTANCE != 0 {
            let mut s = String::with_capacity(20);
            if client_num == local.0 {
                s.push_str("^3     ");
            } else {
                let _ = write!(s, "^3{:7.2}", origin.distance(local.1));
            }
            if self.mode & LOC_SHOWCOORDS != 0 {
                s.push_str(" ^3(");
                self.grid.write_cell(&mut s, origin.x, origin.y);
                s.push(')');
            }
            return s;
        }
        let loc_msg = self.location_msg(origin);
        if loc_msg.eq_ignore_ascii_case("Unknown") {
            if self.mode & LOC_SHOWCOORDS != 0 && self.coords.is_some() {
                let mut s = String::with_capacity(12);
                s.push_str("^3(");
                self.grid.write_cell(&mut s, origin.x, origin.y);
                s.push(')');
                return s;
            }
            return String::new();
        }
        let extra = if self.mode & LOC_SHOWCOORDS != 0 {
            12
        } else {
            0
        };
        let mut s = String::with_capacity(2 + loc_msg.len() + extra);
        s.push_str("^3");
        s.push_str(loc_msg);
        if self.mode & LOC_SHOWCOORDS != 0 {
            s.push_str(" ^3(");
            self.grid.write_cell(&mut s, origin.x, origin.y);
            s.push(')');
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oasis_entities() -> Vec<Vec<(&'static str, &'static str)>> {
        vec![
            vec![
                ("classname", "worldspawn"),
                ("mapcoordsmins", "-4200 4200"),
                ("mapcoordsmaxs", "4200 -4200"),
            ],
            vec![
                ("classname", "target_location"),
                ("message", "Water Pump"),
                ("origin", "100 200 30"),
            ],
            vec![("classname", "target_location"), ("message", "")],
            vec![("classname", "info_player_deathmatch"), ("origin", "1 2 3")],
        ]
    }

    #[test]
    fn worldspawn_mapcoords_and_target_locations_load_from_entities() {
        let mut locs = MapLocations::default();
        locs.load_map_entities(oasis_entities());
        let coords = locs.coords.expect("mapcoords valid");
        assert_eq!(coords.mins, Vec2::new(-4200.0, 4200.0));
        assert_eq!(coords.maxs, Vec2::new(4200.0, -4200.0));
        assert_eq!(locs.locations.len(), 1);
        assert_eq!(locs.locations[0].name, "Water Pump");
        assert_eq!(locs.locations[0].origin, Vec3::new(100.0, 200.0, 30.0));

        // Both keys are required for `cg.mapcoordsValid`.
        let mut partial = MapLocations::default();
        partial.load_map_entities(vec![vec![
            ("classname", "worldspawn"),
            ("mapcoordsmins", "-4200 4200"),
        ]]);
        assert!(partial.coords.is_none());
    }

    #[test]
    fn location_grid_matches_bg_get_location_string() {
        let coords = MapCoords::from_worldspawn(Some("-4200 4200"), Some("4200 -4200")).unwrap();
        let grid = LocationGrid::new(&coords);
        assert_eq!(grid.step, Vec2::splat(1200.0));
        // 8400 / 1200 = 7 cells exactly: grid starts at the top-left corner.
        assert_eq!(grid.start, Vec2::new(-4200.0, 4200.0));
        assert_eq!(grid.cell(-4100.0, 4100.0), "A,0");
        assert_eq!(grid.cell(-2900.0, 2900.0), "B,1");
        assert_eq!(grid.cell(-9000.0, 9000.0), "A,0");
        assert_eq!(coords.location_grid(), grid);
    }

    #[test]
    fn map_coords_validation_projection_and_point_fallback() {
        assert!(MapCoords::from_worldspawn(Some("0 0"), None).is_none());
        assert!(MapCoords::from_worldspawn(Some("0 0"), Some("0 5")).is_none());
        assert_eq!(parse_vec2("12.5 -3"), Some(Vec2::new(12.5, -3.0)));
        assert_eq!(parse_vec2("12.5"), None);

        let coords = MapCoords::from_worldspawn(Some("-4096 4096"), Some("4096 -4096")).unwrap();
        assert_eq!(coords.world_to_norm(Vec2::new(-4096.0, 4096.0)), Vec2::ZERO);
        assert_eq!(coords.world_to_norm(Vec2::new(4096.0, -4096.0)), Vec2::ONE);
        assert_eq!(coords.world_to_norm(Vec2::ZERO), Vec2::splat(0.5));

        assert!(MapCoords::from_points(std::iter::empty()).is_none());
        let fit = MapCoords::from_points([Vec2::new(-100.0, 0.0), Vec2::new(100.0, 200.0)])
            .expect("non-empty points produce square bounds");
        let center = fit.world_to_norm(Vec2::new(0.0, 100.0));
        assert!((center - Vec2::splat(0.5)).length() < 1e-5);
    }

    #[test]
    fn location_file_parses_comments_and_repeats() {
        let text =
            "// header\n/* block\n still */\n10 20 30 \"Main Gate\"\n40 50 60 @\n0 0 0 \"x\"\n";
        let locs = parse_location_file(text);
        assert_eq!(locs.len(), 2);
        assert_eq!(locs[0].name, "Main Gate");
        assert_eq!(locs[1].name, "Main Gate");
        assert_eq!(locs[1].origin, Vec3::new(40.0, 50.0, 60.0));
    }

    #[test]
    fn build_location_string_follows_cg_locations_flags() {
        let mut locs = MapLocations::default();
        locs.load_map_entities(oasis_entities());
        let near = Vec3::new(110.0, 190.0, 30.0);
        let local = (0, Vec3::new(110.0, 190.0, 30.0));

        assert_eq!(
            locs.build_location_string(3, near, LOC_TCHAT, local),
            "^3Water Pump"
        );
        locs.mode = LOC_TCHAT | LOC_SHOWCOORDS;
        assert_eq!(
            locs.build_location_string(3, near, LOC_TCHAT, local),
            "^3Water Pump ^3(D,3)"
        );
        // Flag not enabled: grid coordinates only.
        locs.mode = 0;
        assert_eq!(
            locs.build_location_string(3, near, LOC_TCHAT, local),
            "^3D,3"
        );
        // No named locations: omit the tag rather than printing "Unknown".
        locs.mode = DEFAULT_LOCATIONS_MODE;
        locs.locations.clear();
        assert_eq!(locs.build_location_string(3, near, LOC_TCHAT, local), "");
        locs.mode = LOC_TCHAT | LOC_SHOWCOORDS;
        assert_eq!(
            locs.build_location_string(3, near, LOC_TCHAT, local),
            "^3(D,3)"
        );
        locs.mode = LOC_TCHAT | LOC_SHOWDISTANCE;
        assert_eq!(
            locs.build_location_string(3, Vec3::new(110.0, 290.0, 30.0), LOC_TCHAT, local),
            "^3 100.00"
        );
        assert_eq!(
            locs.build_location_string(0, near, LOC_TCHAT, local),
            "^3     "
        );
    }
}

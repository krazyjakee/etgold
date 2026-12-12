use std::collections::{HashMap, VecDeque};

use etgold_bsp::NAV_AREA_KNOWN_MASK;
use glam::Vec3;

use crate::bots::path::{BotTeam, DEFAULT_INFANTRY_CLEARANCE, NavPath, PathFilter};

/// Default sector dimension (Quake units) for [`SectorPathCache`] keys.
pub const DEFAULT_SECTOR_SIZE: f32 = 1_024.0;
/// Default maximum cached sector-to-sector paths retained in [`SectorPathCache`].
pub const DEFAULT_SECTOR_CACHE_CAPACITY: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct SectorPathKey {
    team: BotTeam,
    disguised_covert: bool,
    include_areas: u32,
    exclude_areas: u32,
    clearance_bucket: u16,
    min_normal_bucket: u16,
    start_sector: (i32, i32),
    goal_sector: (i32, i32),
}

impl SectorPathKey {
    fn from_filter(filter: &PathFilter, start_sector: (i32, i32), goal_sector: (i32, i32)) -> Self {
        let clearance_bucket = if filter.min_clearance.is_finite() {
            filter.min_clearance.clamp(0.0, f32::from(u16::MAX)).round() as u16
        } else {
            u16::MAX
        };
        let min_normal_bucket = if filter.min_normal_z.is_finite() {
            (filter.min_normal_z.clamp(0.0, 1.0) * 100.0).round() as u16
        } else {
            0
        };
        Self {
            team: filter.team,
            disguised_covert: filter.disguised_covert,
            include_areas: filter.include_areas,
            exclude_areas: filter.exclude_areas,
            clearance_bucket,
            min_normal_bucket,
            start_sector,
            goal_sector,
        }
    }

    fn infantry(
        team: BotTeam,
        disguised_covert: bool,
        start_sector: (i32, i32),
        goal_sector: (i32, i32),
    ) -> Self {
        Self {
            team,
            disguised_covert,
            include_areas: NAV_AREA_KNOWN_MASK,
            exclude_areas: 0,
            clearance_bucket: DEFAULT_INFANTRY_CLEARANCE.round() as u16,
            min_normal_bucket: 0,
            start_sector,
            goal_sector,
        }
    }
}

/// Shared sector-to-sector high-level path cache reused across squadmates moving between the same
/// territory/world sectors.
///
/// Automatically clears whenever [`crate::bots::path::DynamicNavState::generation`] changes
/// (e.g. a bridge is built or a barricade is blown).
#[derive(Debug, Clone)]
pub struct SectorPathCache {
    sector_size: f32,
    max_entries: usize,
    nav_generation: u64,
    entries: HashMap<SectorPathKey, NavPath>,
    order: VecDeque<SectorPathKey>,
    hits: u64,
}

impl Default for SectorPathCache {
    fn default() -> Self {
        Self::new(DEFAULT_SECTOR_SIZE, DEFAULT_SECTOR_CACHE_CAPACITY)
    }
}

impl SectorPathCache {
    /// Create a new [`SectorPathCache`] with cell width `sector_size` and capacity `max_entries`.
    #[must_use]
    pub fn new(sector_size: f32, max_entries: usize) -> Self {
        let valid_size = if sector_size.is_finite() && sector_size >= 64.0 {
            sector_size
        } else {
            DEFAULT_SECTOR_SIZE
        };
        Self {
            sector_size: valid_size,
            max_entries: max_entries.max(16),
            nav_generation: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
            hits: 0,
        }
    }

    /// Quantize a Z-up world position into its XY sector coordinates.
    #[inline]
    #[must_use]
    pub fn sector_of(&self, pos: Vec3) -> (i32, i32) {
        (
            (pos.x / self.sector_size).floor() as i32,
            (pos.y / self.sector_size).floor() as i32,
        )
    }

    /// Clear all cached sector paths and reset counters.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    /// Number of cached sector-to-sector paths currently stored.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no cached paths are stored.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Cumulative cache hit count.
    #[inline]
    #[must_use]
    pub const fn hits(&self) -> u64 {
        self.hits
    }

    /// Look up a reusable infantry path between `start`'s and `goal`'s sectors for
    /// `nav_generation`.
    ///
    /// Returns `None` when start and goal lie in the same local sector (so fine local A* runs),
    /// or when the cache generation is stale.
    pub fn lookup(
        &mut self,
        team: BotTeam,
        disguised_covert: bool,
        start: Vec3,
        goal: Vec3,
        nav_generation: u64,
    ) -> Option<NavPath> {
        let key = SectorPathKey::infantry(
            team,
            disguised_covert,
            self.sector_of(start),
            self.sector_of(goal),
        );
        self.lookup_by_key(key, start, goal, nav_generation)
    }

    /// Look up a reusable path keyed by the full traversal [`PathFilter`] (area masks, clearance,
    /// and slope limits) so vehicle and infantry paths can never cross-contaminate.
    pub fn lookup_for_filter(
        &mut self,
        filter: &PathFilter,
        start: Vec3,
        goal: Vec3,
        nav_generation: u64,
    ) -> Option<NavPath> {
        let key = SectorPathKey::from_filter(filter, self.sector_of(start), self.sector_of(goal));
        self.lookup_by_key(key, start, goal, nav_generation)
    }

    fn lookup_by_key(
        &mut self,
        key: SectorPathKey,
        start: Vec3,
        goal: Vec3,
        nav_generation: u64,
    ) -> Option<NavPath> {
        if self.nav_generation != nav_generation {
            self.clear();
            self.nav_generation = nav_generation;
        }
        if key.start_sector == key.goal_sector {
            return None;
        }
        if let Some(cached) = self.entries.get(&key) {
            // A 1024u sector can contain both banks, a bridge deck and the riverbed.
            // Replacing a distant endpoint after funnel smoothing cuts straight through
            // terrain. Only share the route for nearby squadmates on the same level.
            let nearby = |a: Vec3, b: Vec3| {
                (a.z - b.z).abs() <= 48.0
                    && a.truncate().distance_squared(b.truncate()) <= 96.0 * 96.0
            };
            if !nearby(cached.waypoints.first()?.pos, start)
                || !nearby(cached.waypoints.last()?.pos, goal)
            {
                return None;
            }
            self.hits += 1;
            let mut adapted = cached.clone();
            if let Some(first) = adapted.waypoints.first_mut() {
                first.pos = start;
            }
            if let Some(last) = adapted.waypoints.last_mut() {
                last.pos = goal;
            }
            Some(adapted)
        } else {
            None
        }
    }

    /// Cache a complete sector-to-sector infantry `path` for reuse by squadmates.
    pub fn insert(
        &mut self,
        team: BotTeam,
        disguised_covert: bool,
        start: Vec3,
        goal: Vec3,
        path: NavPath,
    ) {
        let key = SectorPathKey::infantry(
            team,
            disguised_covert,
            self.sector_of(start),
            self.sector_of(goal),
        );
        self.insert_by_key(key, path);
    }

    /// Cache a complete sector-to-sector `path` keyed by its traversal [`PathFilter`].
    pub fn insert_for_filter(
        &mut self,
        filter: &PathFilter,
        start: Vec3,
        goal: Vec3,
        path: NavPath,
    ) {
        let key = SectorPathKey::from_filter(filter, self.sector_of(start), self.sector_of(goal));
        self.insert_by_key(key, path);
    }

    fn insert_by_key(&mut self, key: SectorPathKey, path: NavPath) {
        if path.partial {
            return;
        }
        if self.nav_generation != path.nav_generation {
            self.clear();
            self.nav_generation = path.nav_generation;
        }
        if key.start_sector == key.goal_sector {
            return;
        }
        if let Some(slot) = self.entries.get_mut(&key) {
            *slot = path;
            return;
        }
        while self.entries.len() >= self.max_entries {
            if let Some(evicted) = self.order.pop_front() {
                self.entries.remove(&evicted);
            } else {
                break;
            }
        }
        self.order.push_back(key);
        self.entries.insert(key, path);
    }
}

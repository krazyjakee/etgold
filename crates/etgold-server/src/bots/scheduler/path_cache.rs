use std::collections::{HashMap, VecDeque};

use glam::Vec3;

use crate::bots::path::{BotTeam, NavPath};

/// Default sector dimension (Quake units) for [`SectorPathCache`] keys.
pub const DEFAULT_SECTOR_SIZE: f32 = 1_024.0;
/// Default maximum cached sector-to-sector paths retained in [`SectorPathCache`].
pub const DEFAULT_SECTOR_CACHE_CAPACITY: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct SectorPathKey {
    team: BotTeam,
    disguised_covert: bool,
    start_sector: (i32, i32),
    goal_sector: (i32, i32),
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
    misses: u64,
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
            misses: 0,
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

    /// Cumulative cache miss count.
    #[inline]
    #[must_use]
    pub const fn misses(&self) -> u64 {
        self.misses
    }

    /// Look up a reusable path between `start`'s and `goal`'s sectors for `nav_generation`.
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
        if self.nav_generation != nav_generation {
            self.clear();
            self.nav_generation = nav_generation;
        }
        let start_sector = self.sector_of(start);
        let goal_sector = self.sector_of(goal);
        if start_sector == goal_sector {
            self.misses += 1;
            return None;
        }
        let key = SectorPathKey {
            team,
            disguised_covert,
            start_sector,
            goal_sector,
        };
        if let Some(cached) = self.entries.get(&key) {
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
            self.misses += 1;
            None
        }
    }

    /// Cache a complete sector-to-sector `path` for reuse by squadmates.
    pub fn insert(
        &mut self,
        team: BotTeam,
        disguised_covert: bool,
        start: Vec3,
        goal: Vec3,
        path: NavPath,
    ) {
        if path.partial {
            return;
        }
        if self.nav_generation != path.nav_generation {
            self.clear();
            self.nav_generation = path.nav_generation;
        }
        let start_sector = self.sector_of(start);
        let goal_sector = self.sector_of(goal);
        if start_sector == goal_sector {
            return;
        }
        let key = SectorPathKey {
            team,
            disguised_covert,
            start_sector,
            goal_sector,
        };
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

//! Built-in server-side XP save store with 24-hour disconnect expiration and atomic disk
//! persistence.
//!
//! Tracks per-player 7-tree W:ET skill XP keyed by normalized `cl_guid`. While a player is
//! connected, their XP never expires; once all active slots for that GUID disconnect, the
//! expiration clock runs from `disconnected_at_epoch_secs` and entries older than
//! `expiry_secs` (default [`DEFAULT_XPSAVE_EXPIRY_SECS`] = 86,400 s / 24 hours) are purged.

#[cfg(test)]
mod tests;

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use etgold_physics::bg_classes::SK_NUM_SKILLS;
use etgold_vfs::sha256_bytes;

/// Default disconnect expiration window (24 hours = 86,400 seconds).
pub const DEFAULT_XPSAVE_EXPIRY_SECS: u64 = 86_400;
/// Default maximum number of player records retained in [`XpSaveStore`] before LRU eviction.
pub const DEFAULT_MAX_XPSAVE_RECORDS: usize = 32_768;
/// Default filename under `fs_homepath` (outside mod directories so VFS never mounts it).
pub const XPSAVE_STORE_FILENAME: &str = "etgold-xpsave.dat";
/// Hard upper bound per skill tree so corrupt/untrusted data can never overflow `i32` totals.
pub const MAX_SKILL_XP: f32 = 1_000_000.0;

const STORE_MAGIC: &[u8; 4] = b"EGXP";
const STORE_VERSION: u32 = 1;
const MAX_PERSISTED_RECORDS: usize = 1_000_000;
const MAX_PERSISTED_STR_LEN: usize = 256;
const MAX_GUID_LEN: usize = 64;
const MIN_GUID_LEN: usize = 4;
const MAX_NAME_LEN: usize = 64;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

type LruHeapKey = Reverse<(u64, u64, String)>;

/// Normalize and validate a client's `cl_guid` for XP save keying.
///
/// Trims whitespace, uppercases ASCII, and rejects empty, placeholder (`unknown`, `no_guid`,
/// `none`, `null`), all-zero, overlong, or control/punctuation-containing values so players
/// without a real `etkey` never share or overwrite each other's saved XP.
#[must_use]
pub fn normalize_xp_guid(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.len() < MIN_GUID_LEN || trimmed.len() > MAX_GUID_LEN {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return None;
    }
    let upper = trimmed.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "UNKNOWN" | "NO_GUID" | "NOGUID" | "NONE" | "NULL"
    ) {
        return None;
    }
    if upper.bytes().all(|b| b == b'0') {
        return None;
    }
    Some(upper)
}

/// Sanitize a 7-tree skill XP array: clamp non-finite / negative values to `0.0` and cap at
/// [`MAX_SKILL_XP`].
#[must_use]
pub fn sanitize_skill_xp(raw: [f32; SK_NUM_SKILLS]) -> [f32; SK_NUM_SKILLS] {
    let mut out = [0.0f32; SK_NUM_SKILLS];
    for (dst, &src) in out.iter_mut().zip(raw.iter()) {
        *dst = if src.is_finite() && src > 0.0 {
            src.min(MAX_SKILL_XP)
        } else {
            0.0
        };
    }
    out
}

/// Sanitize a player display name for storage and console reporting.
#[must_use]
pub fn sanitize_player_name(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| !c.is_control() && *c != '\\' && *c != '"')
        .take(MAX_NAME_LEN)
        .collect();
    if clean.trim().is_empty() {
        "UnnamedPlayer".to_owned()
    } else {
        clean
    }
}

/// Returns `true` if every skill tree in `skill_xp` has zero XP.
#[must_use]
pub fn is_zero_skill_xp(skill_xp: &[f32; SK_NUM_SKILLS]) -> bool {
    skill_xp.iter().all(|&xp| !xp.is_finite() || xp <= 0.0)
}

/// Integer total XP across all 7 skill trees (matching `PlayerXpStats::total_xp`).
#[must_use]
pub fn total_skill_xp(skill_xp: &[f32; SK_NUM_SKILLS]) -> i32 {
    skill_xp
        .iter()
        .map(|&xp| {
            if xp.is_finite() && xp > 0.0 {
                xp.min(MAX_SKILL_XP).floor() as i32
            } else {
                0
            }
        })
        .sum::<i32>()
        .max(0)
}

/// Persisted XP record for a single player GUID.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedPlayerXp {
    /// Normalized uppercase player GUID (`cl_guid`).
    pub guid: String,
    /// Most recently observed sanitized player name.
    pub last_name: String,
    /// Accumulated XP across all 7 W:ET skill trees.
    pub skill_xp: [f32; SK_NUM_SKILLS],
    /// Unix epoch timestamp (seconds) when the player last disconnected (or was last
    /// checkpointed while online for crash recovery).
    pub disconnected_at_epoch_secs: u64,
}

impl SavedPlayerXp {
    /// Total integer XP across all 7 skill trees.
    #[must_use]
    pub fn total_xp(&self) -> i32 {
        total_skill_xp(&self.skill_xp)
    }
}

#[derive(Debug, Clone)]
struct StoredXpEntry {
    record: SavedPlayerXp,
    last_touch: u64,
}

/// Bounded in-memory and on-disk XP save store with disconnect-only expiration.
///
/// Connected players (tracked via [`Self::on_connect`] / [`Self::on_disconnect`]) never have
/// their XP expired while online. Once a player is disconnected, their entry expires after
/// `expiry_secs` (default 24 hours).
#[derive(Debug)]
pub struct XpSaveStore {
    expiry_secs: u64,
    max_records: usize,
    access_counter: u64,
    records: HashMap<String, StoredXpEntry>,
    /// Refcount of currently connected client slots per normalized GUID (in-memory only).
    active_guids: HashMap<String, usize>,
    /// Lazy min-heap of `(disconnected_at_epoch_secs, last_touch, guid)` for LRU eviction.
    lru_heap: BinaryHeap<LruHeapKey>,
}

impl Default for XpSaveStore {
    fn default() -> Self {
        Self::new(DEFAULT_XPSAVE_EXPIRY_SECS)
    }
}

impl XpSaveStore {
    /// Create a new [`XpSaveStore`] with the given disconnect expiry window (seconds) and default
    /// [`DEFAULT_MAX_XPSAVE_RECORDS`] capacity cap.
    #[must_use]
    pub fn new(expiry_secs: u64) -> Self {
        Self::with_capacity(expiry_secs, DEFAULT_MAX_XPSAVE_RECORDS)
    }

    /// Create a new [`XpSaveStore`] with explicit disconnect expiry window (seconds) and hard
    /// maximum record capacity.
    #[must_use]
    pub fn with_capacity(expiry_secs: u64, max_records: usize) -> Self {
        Self {
            expiry_secs,
            max_records: max_records.max(1),
            access_counter: 0,
            records: HashMap::new(),
            active_guids: HashMap::new(),
            lru_heap: BinaryHeap::new(),
        }
    }

    /// Default persistence path under `fs_homepath` (outside mod directories so VFS never mounts
    /// it).
    #[must_use]
    pub fn default_store_path(home_path: &Path) -> PathBuf {
        home_path.join(XPSAVE_STORE_FILENAME)
    }

    /// Configured disconnect expiration duration in seconds.
    #[must_use]
    pub const fn expiry_secs(&self) -> u64 {
        self.expiry_secs
    }

    /// Update the disconnect expiration duration in seconds at runtime.
    pub fn set_expiry_secs(&mut self, expiry_secs: u64) {
        self.expiry_secs = expiry_secs;
    }

    /// Configured maximum record capacity.
    #[must_use]
    pub const fn max_records(&self) -> usize {
        self.max_records
    }

    /// Number of stored player XP records.
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Returns `true` when no player XP records are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Returns `true` if at least one live slot is currently connected with `guid`.
    #[must_use]
    pub fn is_connected(&self, guid: &str) -> bool {
        self.active_guids.get(guid).is_some_and(|&count| count > 0)
    }

    /// Number of distinct GUIDs currently marked connected.
    #[must_use]
    pub fn connected_guid_count(&self) -> usize {
        self.active_guids.len()
    }

    /// Check whether an offline record timestamp has expired at `now_epoch_secs`.
    #[must_use]
    pub const fn is_timestamp_expired(
        &self,
        disconnected_at_epoch_secs: u64,
        now_epoch_secs: u64,
    ) -> bool {
        now_epoch_secs.saturating_sub(disconnected_at_epoch_secs) >= self.expiry_secs
    }

    /// Remaining seconds until an offline record expires, or `None` if currently connected.
    #[must_use]
    pub fn remaining_secs(&self, guid: &str, now_epoch_secs: u64) -> Option<u64> {
        if self.is_connected(guid) {
            return None;
        }
        let entry = self.records.get(guid)?;
        let elapsed = now_epoch_secs.saturating_sub(entry.record.disconnected_at_epoch_secs);
        Some(self.expiry_secs.saturating_sub(elapsed))
    }

    /// Look up a stored record without checking expiration.
    #[must_use]
    pub fn get(&self, guid: &str) -> Option<&SavedPlayerXp> {
        self.records.get(guid).map(|e| &e.record)
    }

    /// Look up a stored record if it is still valid at `now_epoch_secs` (either currently
    /// connected, or disconnected for less than `expiry_secs`).
    #[must_use]
    pub fn get_valid(&self, guid: &str, now_epoch_secs: u64) -> Option<&SavedPlayerXp> {
        let entry = self.records.get(guid)?;
        if self.is_connected(guid)
            || !self.is_timestamp_expired(entry.record.disconnected_at_epoch_secs, now_epoch_secs)
        {
            Some(&entry.record)
        } else {
            None
        }
    }

    /// Iterate all stored records.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &SavedPlayerXp)> {
        self.records
            .iter()
            .map(|(k, v)| (k.as_str(), &v.record))
    }

    /// Mark `guid` as connected at `now_epoch_secs`.
    ///
    /// If `guid` was previously offline and its saved record had already expired (`>= expiry_secs`
    /// since disconnect), that stale record is removed immediately before marking `guid` online.
    /// Returns `true` if an expired record was purged.
    pub fn on_connect(&mut self, guid: &str, now_epoch_secs: u64) -> bool {
        let mut purged = false;
        if !self.is_connected(guid)
            && let Some(entry) = self.records.get(guid)
            && self.is_timestamp_expired(entry.record.disconnected_at_epoch_secs, now_epoch_secs)
        {
            self.records.remove(guid);
            purged = true;
        }
        *self.active_guids.entry(guid.to_owned()).or_insert(0) += 1;
        purged
    }

    /// Mark one connection slot for `guid` as disconnected at `now_epoch_secs`, optionally
    /// saving `skill_xp` captured from the game host.
    ///
    /// When `skill_xp` is `None` (e.g. client disconnected while downloading before entering the
    /// game, or active host does not expose XP), any existing saved record is preserved untouched
    /// without resetting its disconnect timer.
    ///
    /// Returns `true` if the persisted record map was modified.
    pub fn on_disconnect(
        &mut self,
        guid: &str,
        name: &str,
        skill_xp: Option<[f32; SK_NUM_SKILLS]>,
        now_epoch_secs: u64,
    ) -> bool {
        if let Some(count) = self.active_guids.get_mut(guid) {
            if *count <= 1 {
                self.active_guids.remove(guid);
            } else {
                *count -= 1;
            }
        }
        match skill_xp {
            Some(raw_xp) => self.upsert_record(guid, name, raw_xp, now_epoch_secs),
            None => false,
        }
    }

    /// Snapshot live XP for a connected player (e.g. before map change, `map_restart`, or during
    /// periodic crash-recovery checkpointing) without marking them disconnected.
    ///
    /// Returns `true` if the persisted record map changed materially (XP/name changed, record
    /// created/removed, or checkpoint timestamp advanced by at least `min_timestamp_delta_secs`).
    pub fn checkpoint_connected(
        &mut self,
        guid: &str,
        name: &str,
        skill_xp: [f32; SK_NUM_SKILLS],
        now_epoch_secs: u64,
        min_timestamp_delta_secs: u64,
    ) -> bool {
        let sanitized = sanitize_skill_xp(skill_xp);
        let clean_name = sanitize_player_name(name);
        if is_zero_skill_xp(&sanitized) {
            return self.records.remove(guid).is_some();
        }
        if let Some(existing) = self.records.get(guid) {
            let xp_same = existing.record.skill_xp == sanitized;
            let name_same = existing.record.last_name == clean_name;
            let ts_delta = now_epoch_secs
                .saturating_sub(existing.record.disconnected_at_epoch_secs);
            if xp_same && name_same && ts_delta < min_timestamp_delta_secs {
                return false;
            }
        }
        self.upsert_record(guid, &clean_name, sanitized, now_epoch_secs)
    }

    /// Insert or replace a stored XP record directly (e.g. for administrative tools or tests).
    pub fn upsert(
        &mut self,
        guid: impl Into<String>,
        name: impl AsRef<str>,
        skill_xp: [f32; SK_NUM_SKILLS],
        disconnected_at_epoch_secs: u64,
    ) {
        let guid = guid.into();
        let _ = self.upsert_record(&guid, name.as_ref(), skill_xp, disconnected_at_epoch_secs);
    }

    /// Remove a single player's saved XP record by normalized GUID.
    pub fn remove(&mut self, guid: &str) -> Option<SavedPlayerXp> {
        self.records.remove(guid).map(|e| e.record)
    }

    /// Clear all saved XP records (preserving `active_guids` connection tracking).
    /// Returns the number of removed records.
    pub fn clear(&mut self) -> usize {
        let count = self.records.len();
        self.records.clear();
        self.lru_heap.clear();
        count
    }

    /// Purge all **disconnected** records whose age since disconnect is `>= expiry_secs`.
    /// Connected players are never purged. Returns the number of removed records.
    pub fn purge_expired(&mut self, now_epoch_secs: u64) -> usize {
        let expired_keys: Vec<String> = self
            .records
            .iter()
            .filter_map(|(guid, entry)| {
                if self.is_connected(guid) {
                    return None;
                }
                self.is_timestamp_expired(entry.record.disconnected_at_epoch_secs, now_epoch_secs)
                    .then(|| guid.clone())
            })
            .collect();
        let removed = expired_keys.len();
        for key in expired_keys {
            self.records.remove(&key);
        }
        if removed > 0 {
            self.maybe_compact_lru_heap();
        }
        removed
    }

    fn upsert_record(
        &mut self,
        guid: &str,
        name: &str,
        raw_xp: [f32; SK_NUM_SKILLS],
        disconnected_at_epoch_secs: u64,
    ) -> bool {
        let skill_xp = sanitize_skill_xp(raw_xp);
        if is_zero_skill_xp(&skill_xp) {
            return self.records.remove(guid).is_some();
        }
        let clean_name = sanitize_player_name(name);
        self.access_counter = self.access_counter.wrapping_add(1);
        let touch = self.access_counter;

        if let Some(existing) = self.records.get_mut(guid) {
            let changed = existing.record.skill_xp != skill_xp
                || existing.record.last_name != clean_name
                || existing.record.disconnected_at_epoch_secs != disconnected_at_epoch_secs;
            existing.record.last_name = clean_name;
            existing.record.skill_xp = skill_xp;
            existing.record.disconnected_at_epoch_secs = disconnected_at_epoch_secs;
            existing.last_touch = touch;
            self.lru_heap
                .push(Reverse((disconnected_at_epoch_secs, touch, guid.to_owned())));
            self.maybe_compact_lru_heap();
            return changed;
        }

        while self.records.len() >= self.max_records {
            if !self.evict_one_lru() {
                break;
            }
        }

        let key = guid.to_owned();
        self.lru_heap
            .push(Reverse((disconnected_at_epoch_secs, touch, key.clone())));
        self.records.insert(
            key.clone(),
            StoredXpEntry {
                record: SavedPlayerXp {
                    guid: key,
                    last_name: clean_name,
                    skill_xp,
                    disconnected_at_epoch_secs,
                },
                last_touch: touch,
            },
        );
        self.maybe_compact_lru_heap();
        true
    }

    fn evict_one_lru(&mut self) -> bool {
        let mut deferred_connected: Vec<LruHeapKey> = Vec::new();
        let mut victim: Option<String> = None;
        while let Some(item) = self.lru_heap.pop() {
            let Reverse((ts, touch, ref key)) = item;
            let Some(entry) = self.records.get(key) else {
                continue;
            };
            if entry.last_touch != touch || entry.record.disconnected_at_epoch_secs != ts {
                continue;
            }
            if self.is_connected(key) {
                deferred_connected.push(item);
                continue;
            }
            victim = Some(key.clone());
            break;
        }
        for item in deferred_connected {
            self.lru_heap.push(item);
        }
        if let Some(key) = victim {
            self.records.remove(&key);
            return true;
        }
        // Fallback only when every single slot in memory is currently connected.
        if let Some(key) = self
            .records
            .iter()
            .min_by_key(|(_, e)| (e.record.disconnected_at_epoch_secs, e.last_touch))
            .map(|(k, _)| k.clone())
        {
            self.records.remove(&key);
            return true;
        }
        false
    }

    fn maybe_compact_lru_heap(&mut self) {
        let limit = self.records.len().max(16).saturating_mul(4);
        if self.lru_heap.len() > limit {
            self.rebuild_lru_heap();
        }
    }

    fn rebuild_lru_heap(&mut self) {
        let entries: Vec<LruHeapKey> = self
            .records
            .iter()
            .map(|(guid, entry)| {
                Reverse((
                    entry.record.disconnected_at_epoch_secs,
                    entry.last_touch,
                    guid.clone(),
                ))
            })
            .collect();
        self.lru_heap = BinaryHeap::from(entries);
    }

    /// Persist the store atomically to `path` (temp sibling + `sync_all` + `rename`) with a
    /// SHA-256 integrity trailer.
    pub fn save_to_path(&self, path: &Path) -> io::Result<()> {
        let mut ordered: Vec<(&str, &StoredXpEntry)> = self
            .records
            .iter()
            .map(|(id, entry)| (id.as_str(), entry))
            .collect();
        ordered.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
        let payload = serialize_records_payload(ordered.into_iter(), self.records.len());
        write_payload_atomic(path, &payload)
    }

    /// Load a persisted XP save store from `path`, verifying the magic header, version, and
    /// SHA-256 integrity trailer.
    pub fn load_from_path(
        path: &Path,
        expiry_secs: u64,
        max_records: usize,
    ) -> io::Result<Self> {
        let bytes = fs::read(path)?;
        if bytes.len() < 4 + 4 + 4 + 32 {
            return Err(invalid_data("xpsave store truncated"));
        }
        let body_len = bytes.len() - 32;
        let body = &bytes[..body_len];
        let expected_hash = &bytes[body_len..];
        let actual_hash = sha256_bytes(body);
        if actual_hash.as_slice() != expected_hash {
            return Err(invalid_data("xpsave store checksum mismatch"));
        }

        let mut cur = ByteCursor::new(body);
        if cur.read_bytes(4)? != STORE_MAGIC {
            return Err(invalid_data("invalid xpsave store magic"));
        }
        let version = cur.read_u32()?;
        if version != STORE_VERSION {
            return Err(invalid_data("unsupported xpsave store version"));
        }
        let count = usize::try_from(cur.read_u32()?)
            .map_err(|_| invalid_data("record count overflow"))?;
        if count > MAX_PERSISTED_RECORDS {
            return Err(invalid_data("xpsave store record count exceeds limit"));
        }

        let mut store = Self::with_capacity(expiry_secs, max_records);
        for _ in 0..count {
            let raw_guid = cur.read_string(MAX_PERSISTED_STR_LEN)?;
            let last_name = cur.read_string(MAX_PERSISTED_STR_LEN)?;
            let disconnected_at_epoch_secs = cur.read_u64()?;
            let mut skill_xp = [0.0f32; SK_NUM_SKILLS];
            for slot in &mut skill_xp {
                *slot = cur.read_f32()?;
            }
            let Some(guid) = normalize_xp_guid(Some(&raw_guid)) else {
                continue;
            };
            store.upsert(guid, last_name, skill_xp, disconnected_at_epoch_secs);
        }
        if !cur.is_exhausted() {
            return Err(invalid_data("trailing bytes in xpsave store"));
        }
        Ok(store)
    }

    /// Load from `path` if it exists, pruning already-expired records relative to
    /// `now_epoch_secs`. Falls back cleanly to an empty store (logging a warning) if the file is
    /// missing or corrupted.
    #[must_use]
    pub fn load_or_default(
        path: &Path,
        expiry_secs: u64,
        max_records: usize,
        now_epoch_secs: u64,
    ) -> Self {
        match Self::load_from_path(path, expiry_secs, max_records) {
            Ok(mut store) => {
                let purged = store.purge_expired(now_epoch_secs);
                if purged > 0 {
                    tracing::info!(
                        path = %path.display(),
                        purged,
                        remaining = store.len(),
                        "purged expired XP save records on startup"
                    );
                }
                store
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                Self::with_capacity(expiry_secs, max_records)
            }
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    %err,
                    "failed to load xpsave store; starting with an empty store"
                );
                Self::with_capacity(expiry_secs, max_records)
            }
        }
    }
}

struct PersistJob {
    path: PathBuf,
    records: Vec<(String, StoredXpEntry)>,
}

#[derive(Default)]
struct PersistWorkerState {
    pending: Option<PersistJob>,
    queued_gen: u64,
    completed_gen: u64,
    writes_completed: u64,
    shutdown: bool,
}

/// Coalescing background persistence worker for [`XpSaveStore`].
///
/// Serializes snapshots and performs atomic temp-file + `sync_all` + `rename` writes on a
/// dedicated thread so XP saves never block the 20 Hz server tick loop.
pub struct XpSavePersistWorker {
    shared: Arc<(Mutex<PersistWorkerState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl XpSavePersistWorker {
    /// Spawn the background XP save persistence worker thread.
    #[must_use]
    pub fn spawn() -> Self {
        let shared = Arc::new((Mutex::new(PersistWorkerState::default()), Condvar::new()));
        let thread_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("etgold-xpsave-persist".to_owned())
            .spawn(move || run_persist_worker(&thread_shared))
            .ok();
        Self { shared, handle }
    }

    /// Snapshot `store` and enqueue an asynchronous atomic disk write to `path`, coalescing any
    /// older pending write that has not started yet.
    pub fn enqueue(&self, path: PathBuf, store: &XpSaveStore) {
        if self.handle.is_none() {
            if let Err(err) = store.save_to_path(&path) {
                tracing::warn!(path = %path.display(), %err, "failed to persist xpsave store");
            }
            return;
        }
        let records: Vec<(String, StoredXpEntry)> = store
            .records
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let (lock, cvar) = &*self.shared;
        let mut state = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.queued_gen = state.queued_gen.saturating_add(1);
        state.pending = Some(PersistJob { path, records });
        cvar.notify_one();
    }

    /// Block until all previously enqueued writes have finished (used on clean server shutdown
    /// and in tests).
    pub fn flush(&self) {
        if self.handle.is_none() {
            return;
        }
        let (lock, cvar) = &*self.shared;
        let mut state = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target_gen = state.queued_gen;
        while state.completed_gen < target_gen && !state.shutdown {
            state = cvar
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// Number of completed background writes (useful for tests/telemetry).
    #[cfg(test)]
    pub fn writes_completed(&self) -> u64 {
        let (lock, _) = &*self.shared;
        lock.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .writes_completed
    }
}

impl Drop for XpSavePersistWorker {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let (lock, cvar) = &*self.shared;
            {
                let mut state = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.shutdown = true;
                cvar.notify_all();
            }
            let _ = handle.join();
        }
    }
}

fn run_persist_worker(shared: &(Mutex<PersistWorkerState>, Condvar)) {
    let (lock, cvar) = shared;
    loop {
        let (job, batch_gen) = {
            let mut state = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while state.pending.is_none() && !state.shutdown {
                state = cvar
                    .wait(state)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            match state.pending.take() {
                Some(job) => (job, state.queued_gen),
                None => break,
            }
        };

        let mut ordered: Vec<(&str, &StoredXpEntry)> = job
            .records
            .iter()
            .map(|(id, entry)| (id.as_str(), entry))
            .collect();
        ordered.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
        let payload = serialize_records_payload(ordered.into_iter(), job.records.len());
        if let Err(err) = write_payload_atomic(&job.path, &payload) {
            tracing::warn!(
                path = %job.path.display(),
                %err,
                "background xpsave persistence failed"
            );
        }

        let mut state = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.completed_gen = state.completed_gen.max(batch_gen);
        state.writes_completed = state.writes_completed.saturating_add(1);
        cvar.notify_all();
    }
}

fn serialize_records_payload<'a, I>(ordered: I, count: usize) -> Vec<u8>
where
    I: IntoIterator<Item = (&'a str, &'a StoredXpEntry)>,
{
    let mut payload = Vec::with_capacity(64 + count.saturating_mul(96));
    payload.extend_from_slice(STORE_MAGIC);
    payload.extend_from_slice(&STORE_VERSION.to_le_bytes());
    payload.extend_from_slice(&(count as u32).to_le_bytes());

    for (guid, entry) in ordered {
        let rec = &entry.record;
        write_str(&mut payload, guid);
        write_str(&mut payload, &rec.last_name);
        payload.extend_from_slice(&rec.disconnected_at_epoch_secs.to_le_bytes());
        for &xp in &rec.skill_xp {
            payload.extend_from_slice(&xp.to_le_bytes());
        }
    }

    let checksum = sha256_bytes(&payload);
    payload.extend_from_slice(&checksum);
    payload
}

fn write_payload_atomic(path: &Path, payload: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let tmp_path = temp_sibling_path(path);
    let write_result = (|| -> io::Result<()> {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(payload)?;
        file.sync_all()?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_result
}

fn invalid_data(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn write_str(out: &mut Vec<u8>, s: &str) {
    let mut end = s.len().min(MAX_PERSISTED_STR_LEN);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let bytes = &s.as_bytes()[..end];
    let len = bytes.len() as u16;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
}

fn temp_sibling_path(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "xpsave".to_owned());
    let pid = std::process::id();
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    path.with_file_name(format!("{file_name}.tmp.{pid}.{seq}"))
}

struct ByteCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ByteCursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn is_exhausted(&self) -> bool {
        self.pos == self.data.len()
    }

    fn read_bytes(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| invalid_data("cursor overflow"))?;
        if end > self.data.len() {
            return Err(invalid_data("unexpected EOF in xpsave store"));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u16(&mut self) -> io::Result<u16> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> io::Result<u32> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self) -> io::Result<u64> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_f32(&mut self) -> io::Result<f32> {
        let b = self.read_bytes(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_string(&mut self, max_len: usize) -> io::Result<String> {
        let len = usize::from(self.read_u16()?);
        if len > max_len {
            return Err(invalid_data("string length exceeds limit"));
        }
        let bytes = self.read_bytes(len)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| invalid_data("invalid UTF-8 string in xpsave store"))
    }
}

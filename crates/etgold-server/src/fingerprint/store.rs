//! Bounded LRU fingerprint store, retention pruning, and atomic background persistence.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use etgold_vfs::sha256_bytes;

use super::matcher::{FingerprintMatcher, MatchBreakdown, MatchConfidence};
use super::signals::{
    ClockSkewSignal, HandshakeSignal, IdentityHints, InputSignatureSignal, NetworkSignal,
    PlayerFingerprint,
};

/// Default per-server fingerprint retention period (90 days).
pub const DEFAULT_RETENTION_DAYS: u64 = 90;
/// Default maximum number of records retained in [`FingerprintStore`] before LRU eviction.
pub const DEFAULT_MAX_FINGERPRINT_RECORDS: usize = 16_384;
/// Seconds per day.
pub const SECS_PER_DAY: u64 = 86_400;
/// Standard disclosure text surfaced in server info and operator docs.
pub const PRIVACY_DISCLOSURE_NOTICE: &str = "This server records passive connection and input \
    fingerprints (network prefix, handshake metadata, clock drift, and input step signature) for \
    anti-cheat and ban enforcement. Records are retained for up to 90 days (or until ban expiry) \
    and shared ban lists contain only keyed hashes, never raw data.";

const STORE_MAGIC: &[u8; 4] = b"EGFP";
const STORE_VERSION: u32 = 1;
const MAX_PERSISTED_RECORDS: usize = 1_000_000;
const MAX_PERSISTED_NAMES: usize = 64;
const MAX_PERSISTED_STR_LEN: usize = 1024;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

type LruHeapKey = Reverse<(u64, u64, String)>;

#[derive(Debug, Clone)]
struct StoredFingerprint {
    fp: PlayerFingerprint,
    last_touch: u64,
}

/// Per-server fingerprint store enforcing a bounded LRU / oldest-seen capacity cap, configurable
/// retention policy (default 90 days, keeping banned records until ban expiry), and atomic disk
/// persistence under `fs_homepath`.
#[derive(Debug)]
pub struct FingerprintStore {
    retention_secs: u64,
    max_records: usize,
    access_counter: u64,
    records: HashMap<String, StoredFingerprint>,
    /// Secondary index of banned record IDs so [`Self::find_best_match`] and [`Self::active_bans`]
    /// scan `O(B)` banned records instead of `O(N)` total records.
    banned_ids: HashSet<String>,
    /// Lazy min-heap of `(last_seen_epoch_secs, last_touch, record_id)` for unbanned records.
    unbanned_lru: BinaryHeap<LruHeapKey>,
    /// Lazy min-heap of `(last_seen_epoch_secs, last_touch, record_id)` for banned records, used
    /// only as a fallback when every slot holds a ban.
    banned_lru: BinaryHeap<LruHeapKey>,
}

impl Default for FingerprintStore {
    fn default() -> Self {
        Self::new(DEFAULT_RETENTION_DAYS)
    }
}

impl FingerprintStore {
    /// Create a new [`FingerprintStore`] with the given retention window in days and default
    /// [`DEFAULT_MAX_FINGERPRINT_RECORDS`] LRU capacity cap.
    #[must_use]
    pub fn new(retention_days: u64) -> Self {
        Self::with_capacity(retention_days, DEFAULT_MAX_FINGERPRINT_RECORDS)
    }

    /// Create a new [`FingerprintStore`] with explicit retention window (days) and hard maximum
    /// record count.
    #[must_use]
    pub fn with_capacity(retention_days: u64, max_records: usize) -> Self {
        Self {
            retention_secs: retention_days.max(1).saturating_mul(SECS_PER_DAY),
            max_records: max_records.max(1),
            access_counter: 0,
            records: HashMap::new(),
            banned_ids: HashSet::new(),
            unbanned_lru: BinaryHeap::new(),
            banned_lru: BinaryHeap::new(),
        }
    }

    /// Default persistence file path under `fs_homepath` (outside mod directories so VFS never
    /// mounts it).
    #[must_use]
    pub fn default_store_path(home_path: &Path) -> PathBuf {
        home_path.join("etgold-fingerprints.dat")
    }

    /// Configured maximum record capacity.
    #[must_use]
    pub const fn max_records(&self) -> usize {
        self.max_records
    }

    fn push_lru_entry(&mut self, key: String, last_seen: u64, touch: u64, is_banned: bool) {
        let heap_key = Reverse((last_seen, touch, key));
        if is_banned {
            self.banned_lru.push(heap_key);
        } else {
            self.unbanned_lru.push(heap_key);
        }
    }

    fn pop_live_lru_victim(&mut self, want_banned: bool) -> Option<String> {
        let heap = if want_banned {
            &mut self.banned_lru
        } else {
            &mut self.unbanned_lru
        };
        while let Some(Reverse((last_seen, touch, key))) = heap.pop() {
            let Some(entry) = self.records.get(&key) else {
                continue;
            };
            if entry.last_touch != touch
                || entry.fp.last_seen_epoch_secs != last_seen
                || entry.fp.ban_expires_epoch_secs.is_some() != want_banned
            {
                continue;
            }
            return Some(key);
        }
        None
    }

    fn rebuild_lru_heaps(&mut self) {
        let mut unbanned =
            Vec::with_capacity(self.records.len().saturating_sub(self.banned_ids.len()));
        let mut banned = Vec::with_capacity(self.banned_ids.len());
        for (id, entry) in &self.records {
            let heap_key = Reverse((entry.fp.last_seen_epoch_secs, entry.last_touch, id.clone()));
            if entry.fp.ban_expires_epoch_secs.is_some() {
                banned.push(heap_key);
            } else {
                unbanned.push(heap_key);
            }
        }
        self.unbanned_lru = BinaryHeap::from(unbanned);
        self.banned_lru = BinaryHeap::from(banned);
    }

    fn rebuild_indexes(&mut self) {
        self.banned_ids.clear();
        for (id, entry) in &self.records {
            if entry.fp.ban_expires_epoch_secs.is_some() {
                self.banned_ids.insert(id.clone());
            }
        }
        self.rebuild_lru_heaps();
    }

    fn maybe_compact_lru_heaps(&mut self) {
        let total_heap_entries = self.unbanned_lru.len() + self.banned_lru.len();
        let limit = self.records.len().max(16).saturating_mul(4);
        if total_heap_entries > limit {
            self.rebuild_lru_heaps();
        }
    }

    /// Insert or update a player fingerprint record under a server-local record ID.
    ///
    /// When at `max_records`, evicts the oldest-seen / least-recently-used **non-banned** record
    /// first so a connect flood can never push active bans out of memory; falls back to the oldest
    /// banned record only if every slot holds a ban.
    pub fn upsert(&mut self, record_id: impl Into<String>, fp: PlayerFingerprint) {
        let key = record_id.into();
        self.access_counter = self.access_counter.wrapping_add(1);
        let touch = self.access_counter;
        let last_seen = fp.last_seen_epoch_secs;
        let is_banned = fp.ban_expires_epoch_secs.is_some();

        if let Some(existing) = self.records.get_mut(&key) {
            existing.fp = fp;
            existing.last_touch = touch;
            if is_banned {
                self.banned_ids.insert(key.clone());
            } else {
                self.banned_ids.remove(&key);
            }
            self.push_lru_entry(key, last_seen, touch, is_banned);
            self.maybe_compact_lru_heaps();
            return;
        }

        while self.records.len() >= self.max_records {
            if !self.evict_one_lru() {
                break;
            }
        }

        if is_banned {
            self.banned_ids.insert(key.clone());
        }
        self.push_lru_entry(key.clone(), last_seen, touch, is_banned);
        self.records.insert(
            key,
            StoredFingerprint {
                fp,
                last_touch: touch,
            },
        );
        self.maybe_compact_lru_heaps();
    }

    fn evict_one_lru(&mut self) -> bool {
        let victim = self
            .pop_live_lru_victim(false)
            .or_else(|| self.pop_live_lru_victim(true))
            .or_else(|| {
                if self.records.is_empty() {
                    return None;
                }
                // Fallback if a caller mutated `last_seen_epoch_secs` or `ban_expires_epoch_secs`
                // directly through `get_mut`.
                self.rebuild_indexes();
                self.pop_live_lru_victim(false)
                    .or_else(|| self.pop_live_lru_victim(true))
            });

        if let Some(key) = victim {
            self.records.remove(&key);
            self.banned_ids.remove(&key);
            true
        } else {
            false
        }
    }

    /// Look up a stored fingerprint by record ID.
    #[must_use]
    pub fn get(&self, record_id: &str) -> Option<&PlayerFingerprint> {
        self.records.get(record_id).map(|entry| &entry.fp)
    }

    /// Mutably look up a stored fingerprint and refresh its LRU recency.
    ///
    /// Callers modifying ban state should prefer [`Self::set_ban`] or [`Self::clear_ban`] so the
    /// active-ban secondary index stays synchronized.
    pub fn get_mut(&mut self, record_id: &str) -> Option<&mut PlayerFingerprint> {
        if !self.records.contains_key(record_id) {
            return None;
        }
        self.access_counter = self.access_counter.wrapping_add(1);
        let touch = self.access_counter;
        let (last_seen, is_banned) = {
            let entry = self.records.get_mut(record_id)?;
            entry.last_touch = touch;
            (
                entry.fp.last_seen_epoch_secs,
                entry.fp.ban_expires_epoch_secs.is_some(),
            )
        };
        self.push_lru_entry(record_id.to_owned(), last_seen, touch, is_banned);
        self.maybe_compact_lru_heaps();
        self.records.get_mut(record_id).map(|entry| &mut entry.fp)
    }

    /// Mark an existing record as banned (or clear its ban with `None`) and optionally link an
    /// evidence clip ID. Returns `true` if `record_id` existed.
    pub fn set_ban(
        &mut self,
        record_id: &str,
        expires_epoch_secs: Option<u64>,
        evidence_clip_id: Option<u64>,
    ) -> bool {
        let Some(entry) = self.records.get_mut(record_id) else {
            return false;
        };
        self.access_counter = self.access_counter.wrapping_add(1);
        let touch = self.access_counter;
        entry.last_touch = touch;
        entry.fp.ban_expires_epoch_secs = expires_epoch_secs;
        if evidence_clip_id.is_some() {
            entry.fp.evidence_clip_id = evidence_clip_id;
        }
        let last_seen = entry.fp.last_seen_epoch_secs;
        let is_banned = expires_epoch_secs.is_some();
        if is_banned {
            self.banned_ids.insert(record_id.to_owned());
        } else {
            self.banned_ids.remove(record_id);
        }
        self.push_lru_entry(record_id.to_owned(), last_seen, touch, is_banned);
        self.maybe_compact_lru_heaps();
        true
    }

    /// Clear any active ban on `record_id`. Returns `true` if `record_id` existed.
    pub fn clear_ban(&mut self, record_id: &str) -> bool {
        self.set_ban(record_id, None, None)
    }

    /// Compare `candidate` against all active (unexpired) banned records and return the highest
    /// scoring match, if any reaches at least [`MatchConfidence::Possible`].
    #[must_use]
    pub fn find_best_match(
        &self,
        candidate: &PlayerFingerprint,
        matcher: &FingerprintMatcher,
        now_epoch_secs: u64,
    ) -> Option<(&str, MatchBreakdown)> {
        let mut best: Option<(&str, MatchBreakdown)> = None;
        for id in &self.banned_ids {
            let Some(entry) = self.records.get(id) else {
                continue;
            };
            if !entry
                .fp
                .ban_expires_epoch_secs
                .is_some_and(|exp| exp > now_epoch_secs)
            {
                continue;
            }
            let breakdown = matcher.compare(candidate, &entry.fp);
            if breakdown.confidence == MatchConfidence::None {
                continue;
            }
            let replace = best.as_ref().is_none_or(|(_, prev)| {
                breakdown.confidence > prev.confidence
                    || (breakdown.confidence == prev.confidence
                        && breakdown.total_score > prev.total_score)
            });
            if replace {
                best = Some((id.as_str(), breakdown));
            }
        }
        best
    }

    /// Purge records older than retention unless they carry an active (unexpired) ban.
    pub fn purge_expired(&mut self, now_epoch_secs: u64) -> usize {
        let before = self.records.len();
        let retention = self.retention_secs;
        self.records.retain(|_, entry| {
            if let Some(ban_exp) = entry.fp.ban_expires_epoch_secs {
                return ban_exp > now_epoch_secs;
            }
            now_epoch_secs.saturating_sub(entry.fp.last_seen_epoch_secs) < retention
        });
        self.banned_ids.retain(|id| {
            self.records
                .get(id)
                .is_some_and(|entry| entry.fp.ban_expires_epoch_secs.is_some())
        });
        self.maybe_compact_lru_heaps();
        before.saturating_sub(self.records.len())
    }

    /// Return all active banned records.
    #[must_use]
    pub fn active_bans(&self, now_epoch_secs: u64) -> Vec<(&str, &PlayerFingerprint)> {
        self.banned_ids
            .iter()
            .filter_map(|id| {
                let entry = self.records.get(id)?;
                entry
                    .fp
                    .ban_expires_epoch_secs
                    .is_some_and(|exp| exp > now_epoch_secs)
                    .then_some((id.as_str(), &entry.fp))
            })
            .collect()
    }

    /// Number of stored records.
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Returns `true` if no records are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    #[cfg(test)]
    pub(super) fn banned_index_len(&self) -> usize {
        self.banned_ids.len()
    }

    #[cfg(test)]
    pub(super) fn lru_heap_len(&self) -> usize {
        self.unbanned_lru.len() + self.banned_lru.len()
    }

    /// Atomically persist all stored fingerprint records to `path` using a compact, checksummed
    /// binary format (`temp file -> sync_all -> rename`, zero external serializer deps).
    pub fn save_to_path(&self, path: &Path) -> io::Result<()> {
        let mut ordered: Vec<(&str, &StoredFingerprint)> =
            self.records.iter().map(|(k, v)| (k.as_str(), v)).collect();
        ordered.sort_by(|a, b| {
            a.1.last_touch
                .cmp(&b.1.last_touch)
                .then_with(|| a.0.cmp(b.0))
        });

        let payload = serialize_records_payload(ordered.iter().copied(), ordered.len());
        write_payload_atomic(path, &payload)
    }

    /// Load a persisted [`FingerprintStore`] from `path`, verifying the file magic, version,
    /// field bounds, and trailing SHA-256 integrity digest.
    pub fn load_from_path(
        path: &Path,
        retention_days: u64,
        max_records: usize,
    ) -> io::Result<Self> {
        let raw = fs::read(path)?;
        if raw.len() < 4 + 4 + 4 + 32 {
            return Err(invalid_data("fingerprint store file too short"));
        }
        let body_len = raw.len() - 32;
        let expected_hash = sha256_bytes(&raw[..body_len]);
        if raw[body_len..] != expected_hash {
            return Err(invalid_data("fingerprint store checksum mismatch"));
        }

        let mut cur = ByteCursor::new(&raw[..body_len]);
        if cur.read_bytes(4)? != STORE_MAGIC {
            return Err(invalid_data("fingerprint store bad magic"));
        }
        let version = cur.read_u32()?;
        if version != STORE_VERSION {
            return Err(invalid_data("unsupported fingerprint store version"));
        }
        let count = cur.read_u32()? as usize;
        if count > MAX_PERSISTED_RECORDS {
            return Err(invalid_data("fingerprint store record count exceeds limit"));
        }

        let mut store = Self::with_capacity(retention_days, max_records);
        for _ in 0..count {
            let (id, fp) = read_record(&mut cur)?;
            store.upsert(id, fp);
        }

        if !cur.is_exhausted() {
            return Err(invalid_data("trailing bytes in fingerprint store"));
        }
        Ok(store)
    }

    /// Load a persisted store from `path`, gracefully falling back to an empty store if the file
    /// does not yet exist or is unreadable/corrupt.
    #[must_use]
    pub fn load_or_default(path: &Path, retention_days: u64, max_records: usize) -> Self {
        match Self::load_from_path(path, retention_days, max_records) {
            Ok(store) => store,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                Self::with_capacity(retention_days, max_records)
            }
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    %err,
                    "failed to load persisted fingerprint store; starting with an empty store"
                );
                Self::with_capacity(retention_days, max_records)
            }
        }
    }
}

fn read_record(cur: &mut ByteCursor<'_>) -> io::Result<(String, PlayerFingerprint)> {
    let id = cur.read_string(MAX_PERSISTED_STR_LEN)?;
    let ip = match cur.read_u8()? {
        4 => {
            let b = cur.read_bytes(4)?;
            IpAddr::V4(Ipv4Addr::new(b[0], b[1], b[2], b[3]))
        }
        6 => {
            let b = cur.read_bytes(16)?;
            let mut octets = [0u8; 16];
            octets.copy_from_slice(b);
            IpAddr::V6(Ipv6Addr::from(octets))
        }
        _ => return Err(invalid_data("invalid IP version tag")),
    };
    let asn = match cur.read_u8()? {
        0 => None,
        1 => Some(cur.read_u32()?),
        _ => return Err(invalid_data("invalid ASN option tag")),
    };
    let vpn_or_hosting_asn = cur.read_bool()?;
    let ja3_hash = cur.read_string(MAX_PERSISTED_STR_LEN)?;
    let etgold_key = cur.read_opt_string(MAX_PERSISTED_STR_LEN)?;
    let clock_skew = match cur.read_u8()? {
        0 => None,
        1 => {
            let drift_ppm = cur.read_f32()?;
            let sample_count = cur.read_u32()?;
            let confidence = cur.read_f32()?;
            if !drift_ppm.is_finite() || !confidence.is_finite() {
                return Err(invalid_data("non-finite clock skew value"));
            }
            Some(ClockSkewSignal {
                drift_ppm,
                sample_count,
                confidence: confidence.clamp(0.0, 1.0),
            })
        }
        _ => return Err(invalid_data("invalid clock_skew tag")),
    };
    let input_signature = match cur.read_u8()? {
        0 => None,
        1 => {
            let angle_step_divisor = cur.read_u16()?;
            let divisor_confidence = cur.read_f32()?;
            let median_cmd_interval_ms = cur.read_u16()?;
            if !divisor_confidence.is_finite() {
                return Err(invalid_data("non-finite divisor confidence"));
            }
            Some(InputSignatureSignal {
                angle_step_divisor,
                divisor_confidence: divisor_confidence.clamp(0.0, 1.0),
                median_cmd_interval_ms,
            })
        }
        _ => return Err(invalid_data("invalid input_signature tag")),
    };
    let et_guid = cur.read_opt_string(MAX_PERSISTED_STR_LEN)?;
    let name_count = usize::from(cur.read_u16()?);
    if name_count > MAX_PERSISTED_NAMES {
        return Err(invalid_data("too many identity names"));
    }
    let mut names = Vec::with_capacity(name_count);
    for _ in 0..name_count {
        names.push(cur.read_string(MAX_PERSISTED_STR_LEN)?);
    }
    let auth_account = cur.read_opt_string(MAX_PERSISTED_STR_LEN)?;
    let last_seen_epoch_secs = cur.read_u64()?;
    let ban_expires_epoch_secs = match cur.read_u8()? {
        0 => None,
        1 => Some(cur.read_u64()?),
        _ => return Err(invalid_data("invalid ban_expires tag")),
    };
    let evidence_clip_id = match cur.read_u8()? {
        0 => None,
        1 => Some(cur.read_u64()?),
        _ => return Err(invalid_data("invalid evidence_clip_id tag")),
    };

    Ok((
        id,
        PlayerFingerprint {
            network: NetworkSignal::new(ip, asn, vpn_or_hosting_asn),
            handshake: HandshakeSignal {
                ja3_hash,
                etgold_key,
            },
            clock_skew,
            input_signature,
            identity: IdentityHints {
                et_guid,
                names,
                auth_account,
            },
            last_seen_epoch_secs,
            ban_expires_epoch_secs,
            evidence_clip_id,
        },
    ))
}

struct PersistSnapshot {
    path: PathBuf,
    records: Vec<(String, StoredFingerprint)>,
}

struct PersistQueueState {
    pending: Option<PersistSnapshot>,
    submitted_gen: u64,
    completed_gen: u64,
    writes_completed: u64,
    shutdown: bool,
}

/// Bounded single-thread background persistence worker for [`FingerprintStore`].
///
/// Rapid dirty updates overwrite the single pending slot so snapshots coalesce automatically
/// without unbounded queue growth. Sorting, serialization, SHA-256 checksumming, `sync_all`, and
/// atomic temp-file rename all execute off the server tick thread. Dropping the worker flushes
/// the latest pending snapshot and joins the thread cleanly.
pub struct FingerprintPersistWorker {
    shared: Arc<(Mutex<PersistQueueState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for FingerprintPersistWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FingerprintPersistWorker")
            .field("active", &self.handle.is_some())
            .finish()
    }
}

impl FingerprintPersistWorker {
    /// Spawn the background persistence thread. If thread spawning fails, [`Self::enqueue`] falls
    /// back to synchronous [`FingerprintStore::save_to_path`] so updates are never lost.
    #[must_use]
    pub fn spawn() -> Self {
        let shared = Arc::new((
            Mutex::new(PersistQueueState {
                pending: None,
                submitted_gen: 0,
                completed_gen: 0,
                writes_completed: 0,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let worker_shared = Arc::clone(&shared);
        let handle = match thread::Builder::new()
            .name("etgold-fp-persist".to_owned())
            .spawn(move || persist_worker_loop(worker_shared))
        {
            Ok(handle) => Some(handle),
            Err(err) => {
                tracing::warn!(
                    %err,
                    "failed to spawn fingerprint persistence thread; falling back to sync saves"
                );
                None
            }
        };
        Self { shared, handle }
    }

    /// Snapshot `store` and queue it for background atomic persistence at `path`, coalescing with
    /// any not-yet-started snapshot so rapid dirty updates never pile up.
    pub fn enqueue(&self, path: PathBuf, store: &FingerprintStore) {
        if self.handle.is_none() {
            if let Err(err) = store.save_to_path(&path) {
                tracing::warn!(
                    path = %path.display(),
                    %err,
                    "synchronous fallback fingerprint store persistence failed"
                );
            }
            return;
        }

        let records: Vec<(String, StoredFingerprint)> = store
            .records
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let (lock, cvar) = &*self.shared;
        let mut state = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.pending = Some(PersistSnapshot { path, records });
        state.submitted_gen = state.submitted_gen.saturating_add(1);
        cvar.notify_all();
    }

    /// Block until all previously enqueued snapshots have finished persisting to disk.
    pub fn flush(&self) {
        if self.handle.is_none() {
            return;
        }
        let (lock, cvar) = &*self.shared;
        let mut state = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target_gen = state.submitted_gen;
        while state.completed_gen < target_gen && !state.shutdown {
            state = cvar
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    #[cfg(test)]
    pub(super) fn completed_writes(&self) -> u64 {
        let (lock, _) = &*self.shared;
        lock.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .writes_completed
    }
}

impl Drop for FingerprintPersistWorker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        {
            let mut state = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.shutdown = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn persist_worker_loop(shared: Arc<(Mutex<PersistQueueState>, Condvar)>) {
    let (lock, cvar) = &*shared;
    loop {
        let (snapshot, batch_gen) = {
            let mut state = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            loop {
                if let Some(snapshot) = state.pending.take() {
                    let snapshot_gen = state.submitted_gen;
                    break (snapshot, snapshot_gen);
                }
                if state.shutdown {
                    return;
                }
                state = cvar
                    .wait(state)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        };

        let PersistSnapshot { path, mut records } = snapshot;
        records.sort_by(|a, b| {
            a.1.last_touch
                .cmp(&b.1.last_touch)
                .then_with(|| a.0.cmp(&b.0))
        });
        let payload =
            serialize_records_payload(records.iter().map(|(k, v)| (k.as_str(), v)), records.len());
        if let Err(err) = write_payload_atomic(&path, &payload) {
            tracing::warn!(
                path = %path.display(),
                %err,
                "background fingerprint store persistence failed"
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
    I: IntoIterator<Item = (&'a str, &'a StoredFingerprint)>,
{
    let mut payload = Vec::with_capacity(64 + count.saturating_mul(128));
    payload.extend_from_slice(STORE_MAGIC);
    payload.extend_from_slice(&STORE_VERSION.to_le_bytes());
    payload.extend_from_slice(&(count as u32).to_le_bytes());

    for (id, entry) in ordered {
        let fp = &entry.fp;
        write_str(&mut payload, id);
        match fp.network.ip {
            IpAddr::V4(v4) => {
                payload.push(4);
                payload.extend_from_slice(&v4.octets());
            }
            IpAddr::V6(v6) => {
                payload.push(6);
                payload.extend_from_slice(&v6.octets());
            }
        }
        match fp.network.asn {
            Some(asn) => {
                payload.push(1);
                payload.extend_from_slice(&asn.to_le_bytes());
            }
            None => payload.push(0),
        }
        payload.push(u8::from(fp.network.vpn_or_hosting_asn));
        write_str(&mut payload, &fp.handshake.ja3_hash);
        write_opt_str(&mut payload, fp.handshake.etgold_key.as_deref());
        match fp.clock_skew {
            Some(cs) => {
                payload.push(1);
                payload.extend_from_slice(&cs.drift_ppm.to_le_bytes());
                payload.extend_from_slice(&cs.sample_count.to_le_bytes());
                payload.extend_from_slice(&cs.confidence.to_le_bytes());
            }
            None => payload.push(0),
        }
        match fp.input_signature {
            Some(sig) => {
                payload.push(1);
                payload.extend_from_slice(&sig.angle_step_divisor.to_le_bytes());
                payload.extend_from_slice(&sig.divisor_confidence.to_le_bytes());
                payload.extend_from_slice(&sig.median_cmd_interval_ms.to_le_bytes());
            }
            None => payload.push(0),
        }
        write_opt_str(&mut payload, fp.identity.et_guid.as_deref());
        let name_count = fp.identity.names.len().min(MAX_PERSISTED_NAMES);
        payload.extend_from_slice(&(name_count as u16).to_le_bytes());
        for name in fp.identity.names.iter().take(name_count) {
            write_str(&mut payload, name);
        }
        write_opt_str(&mut payload, fp.identity.auth_account.as_deref());
        payload.extend_from_slice(&fp.last_seen_epoch_secs.to_le_bytes());
        match fp.ban_expires_epoch_secs {
            Some(exp) => {
                payload.push(1);
                payload.extend_from_slice(&exp.to_le_bytes());
            }
            None => payload.push(0),
        }
        match fp.evidence_clip_id {
            Some(clip_id) => {
                payload.push(1);
                payload.extend_from_slice(&clip_id.to_le_bytes());
            }
            None => payload.push(0),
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

fn write_opt_str(out: &mut Vec<u8>, s: Option<&str>) {
    match s {
        Some(val) => {
            out.push(1);
            write_str(out, val);
        }
        None => out.push(0),
    }
}

fn temp_sibling_path(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "fingerprints".to_owned());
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
            return Err(invalid_data("unexpected EOF in fingerprint store"));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> io::Result<u8> {
        Ok(self.read_bytes(1)?[0])
    }

    fn read_bool(&mut self) -> io::Result<bool> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(invalid_data("invalid boolean byte")),
        }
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
            .map_err(|_| invalid_data("invalid UTF-8 string in fingerprint store"))
    }

    fn read_opt_string(&mut self, max_len: usize) -> io::Result<Option<String>> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_string(max_len)?)),
            _ => Err(invalid_data("invalid optional string tag")),
        }
    }
}

//! Net graph history and developer-tools state.

use super::*;

/// Single telemetry sample for the Lagometer / Netgraph ring buffer.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NetGraphSample {
    /// Snapshot arrival latency / ping in milliseconds.
    pub snapshot_latency_ms: f32,
    /// Instantaneous packet loss percentage (`0.0..=100.0`).
    pub packet_loss_pct: f32,
    /// Client-side prediction reconciliation error in Quake units.
    pub prediction_error_units: f32,
    /// Render frame time in milliseconds.
    pub frame_time_ms: f32,
}

/// Fixed-capacity ring buffer powering the `bevy_egui` Lagometer / Netgraph.
#[derive(Resource, Debug, Clone)]
pub struct NetGraphHistory {
    capacity: usize,
    samples: VecDeque<NetGraphSample>,
}

impl Default for NetGraphHistory {
    fn default() -> Self {
        Self::with_capacity(120)
    }
}

impl NetGraphHistory {
    /// Creates an empty ring buffer with the specified maximum sample count.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            samples: VecDeque::with_capacity(cap),
        }
    }

    /// Appends a new sample, evicting the oldest sample when full.
    pub fn push(&mut self, sample: NetGraphSample) {
        if self.samples.len() >= self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
    }

    /// Returns the configured maximum sample capacity.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Returns the number of stored samples.
    #[must_use]
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// Returns `true` if no samples have been recorded yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Iterates over samples in chronological order (oldest to newest).
    pub fn iter(&self) -> impl Iterator<Item = &NetGraphSample> {
        self.samples.iter()
    }

    /// Average snapshot latency in milliseconds across stored samples.
    #[must_use]
    pub fn avg_latency_ms(&self) -> f32 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let sum: f32 = self.samples.iter().map(|s| s.snapshot_latency_ms).sum();
        sum / self.samples.len() as f32
    }

    /// Peak snapshot latency in milliseconds across stored samples.
    #[must_use]
    pub fn max_latency_ms(&self) -> f32 {
        self.samples
            .iter()
            .map(|s| s.snapshot_latency_ms)
            .fold(0.0_f32, f32::max)
    }

    /// Average packet loss percentage across stored samples.
    #[must_use]
    pub fn avg_packet_loss_pct(&self) -> f32 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let sum: f32 = self.samples.iter().map(|s| s.packet_loss_pct).sum();
        sum / self.samples.len() as f32
    }

    /// Maximum prediction error in Quake units across stored samples.
    #[must_use]
    pub fn max_prediction_error(&self) -> f32 {
        self.samples
            .iter()
            .map(|s| s.prediction_error_units)
            .fold(0.0_f32, f32::max)
    }
}

/// Snapshot summary of a replicated entity for the `bevy_egui` Entity Inspector.
#[derive(Debug, Clone, PartialEq)]
pub struct InspectedEntity {
    /// Server `entity_num` (`0..1024`).
    pub entity_num: i32,
    /// Human-readable entity type label (e.g. `"ET_PLAYER"`, `"ET_MISSILE"`).
    pub entity_type: String,
    /// Quake world origin `[x, y, z]`.
    pub origin: [f32; 3],
    /// Quake world angles `[pitch, yaw, roll]`.
    pub angles: [f32; 3],
    /// Model index or shader name.
    pub model_info: String,
    /// Active weapon or team detail.
    pub detail: String,
}

/// Developer debug switches and entity inspector state.
#[derive(Resource, Debug, Clone, Default)]
pub struct DevToolsState {
    /// Render BSP surfaces in wireframe (`r_wireframe`).
    pub wireframe: bool,
    /// Show triangle outlines (`r_showtris`).
    pub show_tris: bool,
    /// Draw entity clip bounding boxes (`r_showbboxes`).
    pub show_bboxes: bool,
    /// Lock BSP PVS cluster culling at current camera position (`r_lockpvs`).
    pub lock_pvs: bool,
    /// Display lightmaps without diffuse albedo (`r_lightmap`).
    pub lightmaps_only: bool,
    /// Highlight shader names under crosshair.
    pub show_shader_names: bool,
    /// Filter query for the entity inspector list.
    pub entity_filter: String,
    /// Currently selected `entity_num` in the inspector.
    pub selected_entity_num: Option<i32>,
    /// Populated snapshot entity list for inspection.
    pub inspected_entities: Vec<InspectedEntity>,
}

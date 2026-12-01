//! Shared live `etlded` harness: server lifecycle, a headless client session that
//! drives the production `CGameRuntime` against real stock BSP clipmaps, scripted `UserCmd`
//! trajectories, prediction / clock oracles, and a UDP impairment proxy built on
//! `etgold_net::netsim`.
//!
//! Gating (used by `crates/etgold-cgame/tests/live_etlded.rs`):
//! - default: every live test prints a loud `SKIP` banner and returns.
//! - `ETGOLD_LIVE=1`: run when `etlded.x86_64` + `etmain/pak0.pk3` are present, skip otherwise.
//! - `ETGOLD_REQUIRE_LIVE=1`: run, and fail fast if anything required is missing.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use etgold_bsp::BspMap;
use etgold_cgame::events::et_events_base;
use etgold_cgame::entity_types::ET_PLAYER;
use etgold_cgame::interp::adjust_position_for_mover_num;
use etgold_cgame::objectives::CS_MODINFO;
use etgold_cgame::{
    CGameFrameInput, CGameModule, CGameOutput, CGameRuntime, ClientEngineApi, EF_TELEPORT_BIT,
    EntityEvent, GameProfile, RecordingEngineApi, SOLID_BMODEL, event_profile, normalize_snapshot,
};
use etgold_net::netsim::SimVerdict;
use etgold_net::{
    ClientEvent, ConnectionState, DEFAULT_MAX_PACKETS, MAX_PS_EVENTS, NetClient, NetClientConfig,
    PacketSimulator, PlayerState, Snapshot, UserCmd, UserCmdPacing, buttons, create_new_usercmd,
    send_packet_if_ready, short2angle,
};
use etgold_physics::{
    CONTENTS_WATER, ClipMap, ENTITYNUM_NONE, ENTITYNUM_WORLD, MASK_PLAYERSOLID, PERS_TEAM, PmFlags,
    STAND_MAXS, STAND_MINS, STAT_HEALTH, SURF_LADDER,
};
use etgold_vfs::{Vfs, VfsConfig};
use glam::Vec3;

mod netsim;
mod oracles;
mod scenarios;
mod server;
mod session;
mod stats;
mod world;

pub use netsim::{FragmentOrder, NetsimConfig, NetsimProxy};
pub use scenarios::{
    COVERT_STEN, Input, Loadout, Scenario, Setup, full_scenarios, mover_scenarios, quick_scenarios,
};
use server::env_flag;
pub use server::{
    Backend, EtldedServer, LiveEnv, ServerSpec, live_env, serial, server_backend,
    synthetic_pak_name,
};
pub use session::{LiveSession, SessionOptions, join_pair, run_pair_for, run_pair_until};
use stats::PredSample;
pub use stats::{ClockStats, DecodeStats, ParityStats};
pub use world::{find_ladder_spot, find_water_spot, is_spawned};

/// etlded antiwarp (`DoClientThinks`, `LAG_MAX_DELTA 25`, `LAG_DECAY 1.02`) splits a usercmd
/// into server-chosen sub-steps once `speed * timeDelta / 1.02 >= 25`, i.e. for a full-speed
/// command spaced >= 26 ms after the previous one. The real client predicts the unsplit move.
const ANTIWARP_SPLIT_GAP_MS: i32 = 26;
/// Differential prediction threshold (Quake units).
pub const MAX_PREDICTION_ERROR: f32 = 0.01;
/// Required fraction of frames with `cg_time` inside the received snapshot window.
pub const MIN_CLOCK_WITHIN_FRACTION: f64 = 0.99;
/// Client frame pacing (~125 fps, `com_maxfps 125`).
const FRAME: Duration = Duration::from_millis(8);
/// Frames after a teleport / respawn / map change that are excluded from parity checks.
const SETTLE_MS: i32 = 600;

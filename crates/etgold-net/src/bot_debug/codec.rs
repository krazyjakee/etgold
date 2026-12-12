//! Binary snapshot encoding and decoding.

use super::*;

/// Quarter-Quake-unit coordinate quantization scale (`0.25u` resolution).
const COORD_SCALE: f32 = 4.0;
/// Maximum finite coordinate magnitude clamped before quantization (`±1,000,000u`).
const MAX_ABS_COORD: f32 = 1_000_000.0;
/// Unit direction quantization scale into `i16` (`[-10000, 10000]`).
const DIR_SCALE: f32 = 10_000.0;
/// Scalar quantization scale for positive radii/weights/priorities (`0.01` resolution).
const CENTI_SCALE: f32 = 100.0;

struct BinWriter {
    buf: Vec<u8>,
}

impl BinWriter {
    fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    fn write_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_i16(&mut self, v: i16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_vec3(&mut self, v: Vec3) {
        self.write_i32(quantize_coord(v.x));
        self.write_i32(quantize_coord(v.y));
        self.write_i32(quantize_coord(v.z));
    }

    fn write_opt_vec3(&mut self, v: Option<Vec3>) {
        match v {
            Some(p) => {
                self.write_u8(1);
                self.write_vec3(p);
            }
            None => self.write_u8(0),
        }
    }

    fn write_opt_unit_dir(&mut self, dir: Option<Vec3>) {
        match dir.filter(|d| d.is_finite() && d.length_squared() > 1e-6) {
            Some(d) => {
                let n = d.normalize();
                self.write_u8(1);
                self.write_i16((n.x * DIR_SCALE).round().clamp(-DIR_SCALE, DIR_SCALE) as i16);
                self.write_i16((n.y * DIR_SCALE).round().clamp(-DIR_SCALE, DIR_SCALE) as i16);
                self.write_i16((n.z * DIR_SCALE).round().clamp(-DIR_SCALE, DIR_SCALE) as i16);
            }
            None => self.write_u8(0),
        }
    }

    fn write_centi_u16(&mut self, val: f32) {
        let clamped = if val.is_finite() {
            (val * CENTI_SCALE).round().clamp(0.0, f32::from(u16::MAX)) as u16
        } else {
            0
        };
        self.write_u16(clamped);
    }

    fn write_str(&mut self, s: &str) {
        let clipped = truncate_utf8(s, MAX_DEBUG_TEXT_LEN);
        self.write_u8(clipped.len() as u8);
        self.buf.extend_from_slice(clipped.as_bytes());
    }
}

struct BinReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn take(&mut self, n: usize, context: &'static str) -> Result<&'a [u8], BotDebugWireError> {
        let rem = self.remaining();
        if rem < n {
            return Err(BotDebugWireError::Truncated {
                context,
                expected: n,
                actual: rem,
            });
        }
        let slice = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }

    fn read_u8(&mut self, context: &'static str) -> Result<u8, BotDebugWireError> {
        Ok(self.take(1, context)?[0])
    }

    fn read_u16(&mut self, context: &'static str) -> Result<u16, BotDebugWireError> {
        let b = self.take(2, context)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_i16(&mut self, context: &'static str) -> Result<i16, BotDebugWireError> {
        let b = self.take(2, context)?;
        Ok(i16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self, context: &'static str) -> Result<u32, BotDebugWireError> {
        let b = self.take(4, context)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_i32(&mut self, context: &'static str) -> Result<i32, BotDebugWireError> {
        let b = self.take(4, context)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self, context: &'static str) -> Result<u64, BotDebugWireError> {
        let b = self.take(8, context)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_vec3(&mut self, context: &'static str) -> Result<Vec3, BotDebugWireError> {
        let x = dequantize_coord(self.read_i32(context)?);
        let y = dequantize_coord(self.read_i32(context)?);
        let z = dequantize_coord(self.read_i32(context)?);
        Ok(Vec3::new(x, y, z))
    }

    fn read_opt_vec3(&mut self, context: &'static str) -> Result<Option<Vec3>, BotDebugWireError> {
        match self.read_u8(context)? {
            0 => Ok(None),
            1 => Ok(Some(self.read_vec3(context)?)),
            v => Err(BotDebugWireError::InvalidEnum { context, value: v }),
        }
    }

    fn read_opt_unit_dir(
        &mut self,
        context: &'static str,
    ) -> Result<Option<Vec3>, BotDebugWireError> {
        match self.read_u8(context)? {
            0 => Ok(None),
            1 => {
                let x = f32::from(self.read_i16(context)?) / DIR_SCALE;
                let y = f32::from(self.read_i16(context)?) / DIR_SCALE;
                let z = f32::from(self.read_i16(context)?) / DIR_SCALE;
                let v = Vec3::new(x, y, z);
                Ok((v.length_squared() > 1e-6).then(|| v.normalize()))
            }
            v => Err(BotDebugWireError::InvalidEnum { context, value: v }),
        }
    }

    fn read_centi_u16(&mut self, context: &'static str) -> Result<f32, BotDebugWireError> {
        Ok(f32::from(self.read_u16(context)?) / CENTI_SCALE)
    }

    fn read_str(&mut self, context: &'static str) -> Result<String, BotDebugWireError> {
        let len = usize::from(self.read_u8(context)?);
        if len > MAX_DEBUG_TEXT_LEN {
            return Err(BotDebugWireError::LimitExceeded(format!(
                "{context} string length {len} exceeds {MAX_DEBUG_TEXT_LEN}"
            )));
        }
        let bytes = self.take(len, context)?;
        let text = std::str::from_utf8(bytes).map_err(|_| BotDebugWireError::InvalidUtf8)?;
        Ok(text.to_owned())
    }

    fn check_count(
        &self,
        count: usize,
        max: usize,
        min_item_bytes: usize,
        context: &'static str,
    ) -> Result<(), BotDebugWireError> {
        if count > max {
            return Err(BotDebugWireError::LimitExceeded(format!(
                "{context} count {count} exceeds maximum {max}"
            )));
        }
        let min_total = count.saturating_mul(min_item_bytes);
        if self.remaining() < min_total {
            return Err(BotDebugWireError::Truncated {
                context,
                expected: min_total,
                actual: self.remaining(),
            });
        }
        Ok(())
    }
}

#[inline]
fn quantize_coord(v: f32) -> i32 {
    if v.is_finite() {
        (v.clamp(-MAX_ABS_COORD, MAX_ABS_COORD) * COORD_SCALE).round() as i32
    } else {
        0
    }
}

#[inline]
fn dequantize_coord(q: i32) -> f32 {
    (q as f32) / COORD_SCALE
}

/// Encode a [`BotDebugSnapshot`] into its bounded binary wire representation.
///
/// Any section exceeding its hard cap is rejected cleanly (never panics or OOMs).
pub fn encode_bot_debug_snapshot(
    snapshot: &BotDebugSnapshot,
) -> Result<Vec<u8>, BotDebugWireError> {
    if snapshot.nav_polys.len() > MAX_DEBUG_POLYS {
        return Err(BotDebugWireError::LimitExceeded(format!(
            "nav_polys count {} exceeds {MAX_DEBUG_POLYS}",
            snapshot.nav_polys.len()
        )));
    }
    if snapshot.gates.len() > MAX_DEBUG_GATES {
        return Err(BotDebugWireError::LimitExceeded(format!(
            "gates count {} exceeds {MAX_DEBUG_GATES}",
            snapshot.gates.len()
        )));
    }
    if snapshot.offmesh_links.len() > MAX_DEBUG_OFFMESH_LINKS {
        return Err(BotDebugWireError::LimitExceeded(format!(
            "offmesh_links count {} exceeds {MAX_DEBUG_OFFMESH_LINKS}",
            snapshot.offmesh_links.len()
        )));
    }
    if snapshot.route_edges.len() > MAX_DEBUG_ROUTE_EDGES {
        return Err(BotDebugWireError::LimitExceeded(format!(
            "route_edges count {} exceeds {MAX_DEBUG_ROUTE_EDGES}",
            snapshot.route_edges.len()
        )));
    }
    if snapshot.goals.len() > MAX_DEBUG_GOALS {
        return Err(BotDebugWireError::LimitExceeded(format!(
            "goals count {} exceeds {MAX_DEBUG_GOALS}",
            snapshot.goals.len()
        )));
    }
    if snapshot.selected_path.len() > MAX_DEBUG_PATH_WAYPOINTS {
        return Err(BotDebugWireError::LimitExceeded(format!(
            "selected_path count {} exceeds {MAX_DEBUG_PATH_WAYPOINTS}",
            snapshot.selected_path.len()
        )));
    }
    if snapshot.los_rays.len() > MAX_DEBUG_LOS_RAYS {
        return Err(BotDebugWireError::LimitExceeded(format!(
            "los_rays count {} exceeds {MAX_DEBUG_LOS_RAYS}",
            snapshot.los_rays.len()
        )));
    }
    if snapshot.bots.len() > MAX_DEBUG_BOT_SUMMARIES {
        return Err(BotDebugWireError::LimitExceeded(format!(
            "bots count {} exceeds {MAX_DEBUG_BOT_SUMMARIES}",
            snapshot.bots.len()
        )));
    }

    let mut w = BinWriter::with_capacity(512);
    w.buf.extend_from_slice(&BOT_DEBUG_MAGIC);
    w.write_u8(BOT_DEBUG_VERSION);
    w.write_u8(u8::from(snapshot.truncated));
    w.write_u16(snapshot.active_layers.bits());
    w.write_u32(snapshot.seq);
    w.write_i32(snapshot.server_time_ms);
    w.write_vec3(snapshot.camera_origin);
    w.write_u16(sanitize_radius(snapshot.inspect_radius).round() as u16);
    match snapshot.selected_bot {
        Some(slot) => {
            w.write_u8(1);
            w.write_u16(slot);
        }
        None => {
            w.write_u8(0);
            w.write_u16(0);
        }
    }
    w.write_u64(snapshot.nav_generation);

    // 1. Navmesh polygons.
    w.write_u16(snapshot.nav_polys.len() as u16);
    for poly in &snapshot.nav_polys {
        if !(3..=MAX_DEBUG_POLY_VERTS).contains(&poly.verts.len()) {
            return Err(BotDebugWireError::LimitExceeded(format!(
                "nav poly vertex count {} must be in 3..={MAX_DEBUG_POLY_VERTS}",
                poly.verts.len()
            )));
        }
        w.write_u8(poly.verts.len() as u8);
        w.write_u32(poly.area_flags);
        w.write_centi_u16(poly.clearance_radius);
        w.write_u16(poly.tile_idx);
        w.write_u16(poly.poly_idx);
        for &v in &poly.verts {
            w.write_vec3(v);
        }
    }

    // 2. Dynamic gates.
    w.write_u16(snapshot.gates.len() as u16);
    for gate in &snapshot.gates {
        w.write_vec3(gate.mins);
        w.write_vec3(gate.maxs);
        w.write_u16(gate.gate_id);
        w.write_u8(gate.state as u8);
        w.write_u32(gate.area_flags);
    }

    // 3. Off-mesh links.
    w.write_u16(snapshot.offmesh_links.len() as u16);
    for link in &snapshot.offmesh_links {
        w.write_vec3(link.start);
        w.write_vec3(link.end);
        w.write_centi_u16(link.radius);
        w.write_u32(link.area_flags);
        w.write_u8(u8::from(link.bidirectional));
    }

    // 4. Weighted route edges.
    w.write_u16(snapshot.route_edges.len() as u16);
    for edge in &snapshot.route_edges {
        w.write_vec3(edge.from);
        w.write_vec3(edge.to);
        w.write_centi_u16(edge.weight);
        w.write_u8(u8::from(edge.enabled));
        w.write_u8(edge.team as u8);
        w.write_str(&edge.label);
    }

    // 5. Active MapGoals.
    w.write_u16(snapshot.goals.len() as u16);
    for goal in &snapshot.goals {
        w.write_u64(goal.id);
        w.write_str(&goal.name);
        w.write_str(&goal.kind_tag);
        w.write_vec3(goal.pos);
        w.write_centi_u16(goal.radius);
        w.write_opt_unit_dir(goal.aim_dir);
        w.write_u8(u8::from(goal.active));
        w.write_u8(goal.team as u8);
        w.write_centi_u16(goal.priority);
        w.write_u8(goal.users_in_progress);
        w.write_u8(goal.max_in_progress);
        w.write_u8(goal.users_in_use);
        w.write_u8(goal.max_in_use);
    }

    // 6. Selected bot A* path + steering target.
    w.write_u16(snapshot.selected_path.len() as u16);
    for wp in &snapshot.selected_path {
        w.write_vec3(wp.pos);
        w.write_u32(wp.area_flags);
        w.write_u8(u8::from(wp.is_offmesh));
    }
    w.write_opt_vec3(snapshot.selected_steer_target);

    // 7. Selected bot perception LOS rays.
    w.write_u16(snapshot.los_rays.len() as u16);
    for ray in &snapshot.los_rays {
        w.write_vec3(ray.start);
        w.write_vec3(ray.end);
        w.write_u8(u8::from(ray.clear));
        w.write_i16(ray.target_slot);
    }

    // 8. Per-bot brain telemetry summaries.
    w.write_u16(snapshot.bots.len() as u16);
    for bot in &snapshot.bots {
        w.write_u16(bot.slot);
        w.write_str(&bot.name);
        w.write_u8(bot.team);
        w.write_u8(bot.class);
        w.write_vec3(bot.origin);
        w.write_i16(bot.health);
        w.write_u8(bot.vital as u8);
        w.write_u32(bot.stalled_ms);
        w.write_str(&bot.job);
        w.write_opt_vec3(bot.goal_pos);
        w.write_opt_vec3(bot.steer_target);
        w.write_u16(bot.path_waypoints);
        w.write_u8(u8::from(bot.path_partial));
        w.write_u8(bot.perceived_targets);
    }

    if w.buf.len() > MAX_BOT_DEBUG_PAYLOAD_BYTES {
        return Err(BotDebugWireError::TooLarge {
            actual: w.buf.len(),
            max: MAX_BOT_DEBUG_PAYLOAD_BYTES,
        });
    }
    Ok(w.buf)
}

/// Decode a bounded binary [`BotDebugSnapshot`] payload safely from untrusted bytes.
pub fn decode_bot_debug_snapshot(bytes: &[u8]) -> Result<BotDebugSnapshot, BotDebugWireError> {
    if bytes.len() > MAX_BOT_DEBUG_PAYLOAD_BYTES {
        return Err(BotDebugWireError::TooLarge {
            actual: bytes.len(),
            max: MAX_BOT_DEBUG_PAYLOAD_BYTES,
        });
    }
    let mut r = BinReader::new(bytes);
    let magic_slice = r.take(4, "header.magic")?;
    let magic = [
        magic_slice[0],
        magic_slice[1],
        magic_slice[2],
        magic_slice[3],
    ];
    if magic != BOT_DEBUG_MAGIC {
        return Err(BotDebugWireError::InvalidMagic(magic));
    }
    let version = r.read_u8("header.version")?;
    if version != BOT_DEBUG_VERSION {
        return Err(BotDebugWireError::UnsupportedVersion {
            found: version,
            expected: BOT_DEBUG_VERSION,
        });
    }
    let truncated = match r.read_u8("header.truncated")? {
        0 => false,
        1 => true,
        v => {
            return Err(BotDebugWireError::InvalidEnum {
                context: "header.truncated",
                value: v,
            });
        }
    };
    let active_layers = BotDebugLayers::from_bits_truncate(r.read_u16("header.layers")?);
    let seq = r.read_u32("header.seq")?;
    let server_time_ms = r.read_i32("header.server_time_ms")?;
    let camera_origin = r.read_vec3("header.camera_origin")?;
    let inspect_radius = sanitize_radius(f32::from(r.read_u16("header.inspect_radius")?));
    let has_selected = r.read_u8("header.has_selected")?;
    let selected_slot = r.read_u16("header.selected_bot")?;
    let selected_bot = match has_selected {
        0 => None,
        1 => Some(selected_slot),
        v => {
            return Err(BotDebugWireError::InvalidEnum {
                context: "header.has_selected",
                value: v,
            });
        }
    };
    let nav_generation = r.read_u64("header.nav_generation")?;

    // 1. Navmesh polygons (min 11 + 3*12 = 47 bytes each).
    let poly_count = usize::from(r.read_u16("nav_polys.count")?);
    r.check_count(poly_count, MAX_DEBUG_POLYS, 47, "nav_polys")?;
    let mut nav_polys = Vec::with_capacity(poly_count);
    for _ in 0..poly_count {
        let vert_count = usize::from(r.read_u8("nav_poly.verts")?);
        if !(3..=MAX_DEBUG_POLY_VERTS).contains(&vert_count) {
            return Err(BotDebugWireError::LimitExceeded(format!(
                "nav_poly vertex count {vert_count} outside 3..={MAX_DEBUG_POLY_VERTS}"
            )));
        }
        let area_flags = r.read_u32("nav_poly.area_flags")?;
        let clearance_radius = r.read_centi_u16("nav_poly.clearance")?;
        let tile_idx = r.read_u16("nav_poly.tile_idx")?;
        let poly_idx = r.read_u16("nav_poly.poly_idx")?;
        let mut verts = Vec::with_capacity(vert_count);
        for _ in 0..vert_count {
            verts.push(r.read_vec3("nav_poly.vert")?);
        }
        nav_polys.push(DebugNavPoly {
            verts,
            area_flags,
            clearance_radius,
            tile_idx,
            poly_idx,
        });
    }

    // 2. Dynamic gates (31 bytes each).
    let gate_count = usize::from(r.read_u16("gates.count")?);
    r.check_count(gate_count, MAX_DEBUG_GATES, 31, "gates")?;
    let mut gates = Vec::with_capacity(gate_count);
    for _ in 0..gate_count {
        let mins = r.read_vec3("gate.mins")?;
        let maxs = r.read_vec3("gate.maxs")?;
        let gate_id = r.read_u16("gate.id")?;
        let state = DebugGateState::from_u8(r.read_u8("gate.state")?)?;
        let area_flags = r.read_u32("gate.area_flags")?;
        gates.push(DebugDynamicGate {
            mins,
            maxs,
            gate_id,
            state,
            area_flags,
        });
    }

    // 3. Off-mesh links (31 bytes each).
    let link_count = usize::from(r.read_u16("offmesh.count")?);
    r.check_count(link_count, MAX_DEBUG_OFFMESH_LINKS, 31, "offmesh_links")?;
    let mut offmesh_links = Vec::with_capacity(link_count);
    for _ in 0..link_count {
        let start = r.read_vec3("offmesh.start")?;
        let end = r.read_vec3("offmesh.end")?;
        let radius = r.read_centi_u16("offmesh.radius")?;
        let area_flags = r.read_u32("offmesh.area_flags")?;
        let bidirectional = read_bool(&mut r, "offmesh.bidirectional")?;
        offmesh_links.push(DebugOffMeshLink {
            start,
            end,
            radius,
            area_flags,
            bidirectional,
        });
    }

    // 4. Weighted route edges (min 29 bytes each).
    let route_count = usize::from(r.read_u16("routes.count")?);
    r.check_count(route_count, MAX_DEBUG_ROUTE_EDGES, 29, "route_edges")?;
    let mut route_edges = Vec::with_capacity(route_count);
    for _ in 0..route_count {
        let from = r.read_vec3("route.from")?;
        let to = r.read_vec3("route.to")?;
        let weight = r.read_centi_u16("route.weight")?;
        let enabled = read_bool(&mut r, "route.enabled")?;
        let team = DebugGoalTeam::from_u8(r.read_u8("route.team")?)?;
        let label = r.read_str("route.label")?;
        route_edges.push(DebugRouteEdge {
            from,
            to,
            weight,
            enabled,
            team,
            label,
        });
    }

    // 5. MapGoals (min 33 bytes each).
    let goal_count = usize::from(r.read_u16("goals.count")?);
    r.check_count(goal_count, MAX_DEBUG_GOALS, 33, "goals")?;
    let mut goals = Vec::with_capacity(goal_count);
    for _ in 0..goal_count {
        let id = r.read_u64("goal.id")?;
        let name = r.read_str("goal.name")?;
        let kind_tag = r.read_str("goal.kind_tag")?;
        let pos = r.read_vec3("goal.pos")?;
        let radius = r.read_centi_u16("goal.radius")?;
        let aim_dir = r.read_opt_unit_dir("goal.aim_dir")?;
        let active = read_bool(&mut r, "goal.active")?;
        let team = DebugGoalTeam::from_u8(r.read_u8("goal.team")?)?;
        let priority = r.read_centi_u16("goal.priority")?;
        let users_in_progress = r.read_u8("goal.users_in_progress")?;
        let max_in_progress = r.read_u8("goal.max_in_progress")?;
        let users_in_use = r.read_u8("goal.users_in_use")?;
        let max_in_use = r.read_u8("goal.max_in_use")?;
        goals.push(DebugMapGoal {
            id,
            name,
            kind_tag,
            pos,
            radius,
            aim_dir,
            active,
            team,
            priority,
            users_in_progress,
            max_in_progress,
            users_in_use,
            max_in_use,
        });
    }

    // 6. Selected bot path (17 bytes each) + steering target.
    let wp_count = usize::from(r.read_u16("selected_path.count")?);
    r.check_count(wp_count, MAX_DEBUG_PATH_WAYPOINTS, 17, "selected_path")?;
    let mut selected_path = Vec::with_capacity(wp_count);
    for _ in 0..wp_count {
        let pos = r.read_vec3("waypoint.pos")?;
        let area_flags = r.read_u32("waypoint.area_flags")?;
        let is_offmesh = read_bool(&mut r, "waypoint.is_offmesh")?;
        selected_path.push(DebugPathWaypoint {
            pos,
            area_flags,
            is_offmesh,
        });
    }
    let selected_steer_target = r.read_opt_vec3("selected_steer_target")?;

    // 7. Perception LOS rays (27 bytes each).
    let ray_count = usize::from(r.read_u16("los_rays.count")?);
    r.check_count(ray_count, MAX_DEBUG_LOS_RAYS, 27, "los_rays")?;
    let mut los_rays = Vec::with_capacity(ray_count);
    for _ in 0..ray_count {
        let start = r.read_vec3("los.start")?;
        let end = r.read_vec3("los.end")?;
        let clear = read_bool(&mut r, "los.clear")?;
        let target_slot = r.read_i16("los.target_slot")?;
        los_rays.push(DebugLosRay {
            start,
            end,
            clear,
            target_slot,
        });
    }

    // 8. Per-bot brain telemetry summaries (min 31 bytes each).
    let bot_count = usize::from(r.read_u16("bots.count")?);
    r.check_count(bot_count, MAX_DEBUG_BOT_SUMMARIES, 31, "bots")?;
    let mut bots = Vec::with_capacity(bot_count);
    for _ in 0..bot_count {
        let slot = r.read_u16("bot.slot")?;
        let name = r.read_str("bot.name")?;
        let team = r.read_u8("bot.team")?;
        let class = r.read_u8("bot.class")?;
        let origin = r.read_vec3("bot.origin")?;
        let health = r.read_i16("bot.health")?;
        let vital = DebugBotVital::from_u8(r.read_u8("bot.vital")?)?;
        let stalled_ms = r.read_u32("bot.stalled_ms")?;
        let job = r.read_str("bot.job")?;
        let goal_pos = r.read_opt_vec3("bot.goal_pos")?;
        let steer_target = r.read_opt_vec3("bot.steer_target")?;
        let path_waypoints = r.read_u16("bot.path_waypoints")?;
        let path_partial = read_bool(&mut r, "bot.path_partial")?;
        let perceived_targets = r.read_u8("bot.perceived_targets")?;
        bots.push(DebugBotSummary {
            slot,
            name,
            team,
            class,
            origin,
            health,
            vital,
            stalled_ms,
            job,
            goal_pos,
            steer_target,
            path_waypoints,
            path_partial,
            perceived_targets,
        });
    }

    if r.remaining() != 0 {
        return Err(BotDebugWireError::TrailingBytes(r.remaining()));
    }

    Ok(BotDebugSnapshot {
        seq,
        server_time_ms,
        active_layers,
        camera_origin,
        inspect_radius,
        selected_bot,
        nav_generation,
        nav_polys,
        gates,
        offmesh_links,
        route_edges,
        goals,
        selected_path,
        selected_steer_target,
        los_rays,
        bots,
        truncated,
    })
}

fn read_bool(r: &mut BinReader<'_>, context: &'static str) -> Result<bool, BotDebugWireError> {
    match r.read_u8(context)? {
        0 => Ok(false),
        1 => Ok(true),
        value => Err(BotDebugWireError::InvalidEnum { context, value }),
    }
}

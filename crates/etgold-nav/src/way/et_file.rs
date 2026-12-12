//! ET waypoint files store edges alongside each node. Version 9 uses
//! stop-bit integers and signed deltas relative to the source node.
use etgold_bsp::EGW_HARD_COORD_BOUND;

use super::codec::{WayReader, validate_way_vec3};
use super::*;

impl WayReader<'_> {
    fn packed(&mut self) -> Result<u64, WayError> {
        let mut value = 0;
        for shift in (0..64).step_by(7) {
            let byte = self.read_u8("packed integer")?;
            let bits = u64::from(byte & 127);
            if shift == 63 && bits > 1 {
                break;
            }
            value |= bits << shift;
            if byte & 128 != 0 {
                return Ok(value);
            }
        }
        Err(WayError::InvalidData("oversized packed integer".into()))
    }

    fn count(&mut self, packed: bool, limit: usize) -> Result<usize, WayError> {
        let n = if packed {
            self.packed()?
        } else {
            u64::from(self.read_u8("count")?)
        };
        if n > limit as u64 {
            return Err(WayError::LimitExceeded("waypoint field count".into()));
        }
        Ok(n as usize)
    }

    fn field(&mut self, packed: bool) -> Result<String, WayError> {
        let n = self.count(packed, MAX_WAY_STRING_LEN)?;
        self.string(n, "waypoint property")
    }
}

fn flags(raw: u64) -> u64 {
    use way_flags as f;
    let mut out = raw & f::TEAM_ONLY;
    for (bit, flag) in [
        (5, f::CLOSED),
        (6, f::CROUCH),
        (7, f::DOOR),
        (8, f::JUMP),
        (9, f::CLIMB),
        (10, f::SNEAK),
        (12, f::TELEPORT),
        (18, f::JUMP_LOW),
        (20, f::PRONE),
        (21, f::WATER),
        (22, f::WATER),
        (27, f::JUMP),
        (30, f::INFILTRATOR),
        (37, f::BLOCKABLE),
        (38, f::BLOCKABLE),
        (39, f::SPRINT),
        (40, f::BLOCKABLE),
    ] {
        if raw & (1_u64 << bit) != 0 {
            out |= flag;
        }
    }
    out
}

pub(super) fn decode(
    bytes: &[u8],
    version: u8,
    count: usize,
    comments: String,
) -> Result<WayGraph, WayError> {
    let mut r = WayReader::new(&bytes[293..]);
    let packed = version == 9;
    if !packed {
        r.read_u32("next uid")?;
    }
    if count > r.remaining() / 14 {
        return Err(WayError::InvalidData("short waypoint array".into()));
    }
    let mut waypoints = Vec::with_capacity(count);
    let mut previous = 0_u32;
    for index in 0..count {
        let mask = if packed { r.read_u8("field mask")? } else { 7 };
        if mask & 128 != 0 || mask & 24 == 24 {
            return Err(WayError::InvalidData("invalid waypoint field mask".into()));
        }
        let mut uid = if mask & 32 != 0 {
            u32::try_from(r.packed()?).map_err(|_| WayError::InvalidData("uid".into()))?
        } else {
            previous.saturating_add(1)
        };
        let position = r.read_vec3("position")?;
        validate_way_vec3("position", position)?;
        let mut facing = if mask & 64 != 0 {
            r.read_vec3("facing")?
        } else {
            Vec3::ZERO
        };
        let raw = if !packed {
            r.read_u64("flags")?
        } else if mask & 1 != 0 {
            r.packed()?
        } else {
            0
        };
        let mut radius = if mask & 8 != 0 {
            f32::from(r.read_u8("radius")?)
        } else if mask & 16 != 0 {
            r.read_f32("radius")?
        } else {
            35.0
        };
        let name = if !packed {
            let n = r.read_u32("name length")? as usize;
            r.string(n, "waypoint name")?
        } else if mask & 2 != 0 {
            r.field(true)?
        } else {
            String::new()
        };
        let mut properties = BTreeMap::new();
        if mask & 4 != 0 {
            for _ in 0..r.count(packed, MAX_PROPERTIES_PER_WAYPOINT)? {
                properties.insert(r.field(packed)?, r.field(packed)?);
            }
        }
        let edges = r.count(packed, MAX_CONNECTIONS_PER_WAYPOINT)?;
        let mut connections = Vec::with_capacity(edges);
        for _ in 0..edges {
            let dest = if packed {
                let delta = u32::try_from(r.packed()?)
                    .map_err(|_| WayError::InvalidData("edge offset".into()))?;
                let offset = i64::from(delta >> 1) ^ -i64::from(delta & 1);
                index as i64 + offset
            } else {
                let dest = r.read_u32("target")?;
                r.read_u32("legacy link attributes")?;
                i64::from(dest)
            };
            if !(0..count as i64).contains(&dest) {
                return Err(WayError::InvalidData("edge outside graph".into()));
            }
            connections.push(WayConnection {
                target_index: dest as u32,
                flags: 0,
            });
        }
        if !packed {
            radius = r.read_f32("radius")?;
            facing = r.read_vec3("facing")?;
            uid = r.read_u32("uid")?;
            r.read_u32("reserved")?;
        }
        validate_way_vec3("facing", facing)?;
        if !(0.0..=EGW_HARD_COORD_BOUND).contains(&radius) {
            return Err(WayError::OutOfBounds("waypoint radius".into()));
        }
        previous = uid;
        waypoints.push(WayWaypoint {
            uid,
            position,
            radius,
            facing,
            flags: flags(raw),
            name,
            properties,
            connections,
        });
    }
    Ok(WayGraph {
        version,
        comments,
        waypoints,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_relative_edges_are_signed_and_bounded() {
        let mut data = vec![0; 293];
        data[0] = 9;
        data[1] = 2;
        for edge in [0x82, 0x81] {
            data.push(3);
            data.extend([0; 12]);
            data.extend([0xa0, 0x81, b'x', 0x81, edge]);
        }
        let graph = WayGraph::decode(&data).unwrap();
        assert_eq!(graph.waypoints[0].flags, way_flags::CLOSED);
        assert_eq!(graph.waypoints[1].connections[0].target_index, 0);
        data.pop();
        data.extend([0; 11]);
        assert!(WayGraph::decode(&data).is_err());
    }

    #[test]
    fn legacy_edges_precede_radius_and_uid() {
        let mut data = vec![0; 297];
        data[0] = 8;
        data[1] = 1;
        data.extend([0; 25]);
        data.push(1);
        data.extend([0; 8]);
        data.extend(50_f32.to_le_bytes());
        data.extend([0; 12]);
        data.extend(17_u32.to_le_bytes());
        data.extend([0; 4]);
        let wp = &WayGraph::decode(&data).unwrap().waypoints[0];
        assert_eq!((wp.radius, wp.uid), (50.0, 17));
        assert_eq!(wp.connections.len(), 1);
    }
}

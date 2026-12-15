use std::collections::BTreeSet;

use etgold_vfs::Vfs;
use glam::Vec3;

use crate::egw::EGW_HARD_COORD_BOUND;

use super::types::{
    ENAV_FORMAT_VERSION, ENAV_HEADER_BYTES, ENAV_MAGIC, EgwNavMesh, LINK_BYTES, MAX_NAV_BYTES,
    MAX_NAV_LINKS_PER_TILE, MAX_NAV_OFFMESH_LINKS, MAX_NAV_POLYS_PER_TILE, MAX_NAV_TILES,
    MAX_NAV_VERTS_PER_POLY, MAX_NAV_VERTS_PER_TILE, MIN_POLY_BYTES, NavLink, NavMeshError,
    NavOffMeshLink, NavPoly, NavPolyRef, NavPolyVerts, NavTile, OFFMESH_BYTES, SENTINEL_POLY_REF,
    TILE_HEADER_BYTES, VERT_BYTES,
};

impl EgwNavMesh {
    /// Canonical VFS path for `map_name`'s navigation mesh (`maps/<name>.egwnav`).
    #[must_use]
    pub fn vfs_path(map_name: &str) -> String {
        let trimmed = map_name.trim().replace('\\', "/");
        let stripped = trimmed.trim_start_matches('/');
        let with_prefix = if stripped.to_ascii_lowercase().starts_with("maps/") {
            stripped.to_owned()
        } else {
            format!("maps/{stripped}")
        };
        let lower = with_prefix.to_ascii_lowercase();
        if lower.ends_with(".egwnav") {
            with_prefix
        } else if lower.ends_with(".egw") {
            format!("{with_prefix}nav")
        } else if lower.ends_with(".bsp") {
            format!("{}.egwnav", &with_prefix[..with_prefix.len() - 4])
        } else {
            format!("{with_prefix}.egwnav")
        }
    }

    /// Load and validate `maps/<map_name>.egwnav` from `vfs`: returns `None` when no navmesh
    /// exists, or `Some(Result)` when the asset exists.
    pub fn load_from_vfs(vfs: &Vfs, map_name: &str) -> Option<Result<Self, NavMeshError>> {
        let path = Self::vfs_path(map_name);
        if !vfs.exists(&path) {
            return None;
        }
        Some(
            vfs.read_bytes(&path)
                .map_err(|err| NavMeshError::Vfs(format!("failed to read '{path}': {err}")))
                .and_then(|bytes| Self::decode(&bytes)),
        )
    }

    /// Validate all structural, numeric, cap, index, and link invariants on this navmesh.
    pub fn validate(&self) -> Result<(), NavMeshError> {
        if self.version != ENAV_FORMAT_VERSION {
            return Err(NavMeshError::UnsupportedVersion {
                found: self.version,
                expected: ENAV_FORMAT_VERSION,
            });
        }
        if !is_valid_coord(self.origin_xy[0]) || !is_valid_coord(self.origin_xy[1]) {
            return Err(NavMeshError::OutOfBounds(format!(
                "origin_xy {:?} exceeds hard coordinate bound ±{EGW_HARD_COORD_BOUND}",
                self.origin_xy
            )));
        }
        if !self.tile_size.is_finite()
            || self.tile_size <= 0.0
            || self.tile_size > EGW_HARD_COORD_BOUND * 2.0
        {
            return Err(NavMeshError::OutOfBounds(format!(
                "tile_size {} must be finite and positive",
                self.tile_size
            )));
        }
        if !self.agent_radius.is_finite()
            || self.agent_radius <= 0.0
            || self.agent_radius > EGW_HARD_COORD_BOUND
        {
            return Err(NavMeshError::OutOfBounds(format!(
                "agent_radius {} must be finite and positive",
                self.agent_radius
            )));
        }
        if !self.agent_height.is_finite()
            || self.agent_height <= 0.0
            || self.agent_height > EGW_HARD_COORD_BOUND
        {
            return Err(NavMeshError::OutOfBounds(format!(
                "agent_height {} must be finite and positive",
                self.agent_height
            )));
        }
        if !self.agent_crouch_height.is_finite()
            || self.agent_crouch_height <= 0.0
            || self.agent_crouch_height > self.agent_height
        {
            return Err(NavMeshError::OutOfBounds(format!(
                "agent_crouch_height {} must be in (0, agent_height={}]",
                self.agent_crouch_height, self.agent_height
            )));
        }
        if !self.max_step_height.is_finite()
            || self.max_step_height < 0.0
            || self.max_step_height > EGW_HARD_COORD_BOUND
        {
            return Err(NavMeshError::OutOfBounds(format!(
                "max_step_height {} must be finite and non-negative",
                self.max_step_height
            )));
        }
        validate_bounds3("world", self.world_mins, self.world_maxs)?;

        if self.tiles.len() > MAX_NAV_TILES {
            return Err(NavMeshError::LimitExceeded(format!(
                "tile count {} exceeds MAX_NAV_TILES ({MAX_NAV_TILES})",
                self.tiles.len()
            )));
        }
        if self.offmesh_links.len() > MAX_NAV_OFFMESH_LINKS {
            return Err(NavMeshError::LimitExceeded(format!(
                "offmesh_links count {} exceeds MAX_NAV_OFFMESH_LINKS ({MAX_NAV_OFFMESH_LINKS})",
                self.offmesh_links.len()
            )));
        }

        let mut seen_tiles = BTreeSet::new();
        for (tile_idx, tile) in self.tiles.iter().enumerate() {
            if tile.tx >= self.grid_dims[0] || tile.ty >= self.grid_dims[1] {
                return Err(NavMeshError::OutOfBounds(format!(
                    "tiles[{tile_idx}] coords ({}, {}) exceed grid_dims {:?}",
                    tile.tx, tile.ty, self.grid_dims
                )));
            }
            if !seen_tiles.insert((tile.tx, tile.ty)) {
                return Err(NavMeshError::InvalidGeometry(format!(
                    "duplicate tile grid coordinate ({}, {})",
                    tile.tx, tile.ty
                )));
            }
            validate_bounds3("tile", tile.mins, tile.maxs)?;
            if tile.verts.len() > MAX_NAV_VERTS_PER_TILE {
                return Err(NavMeshError::LimitExceeded(format!(
                    "tiles[{tile_idx}].verts count {} exceeds MAX_NAV_VERTS_PER_TILE \
                     ({MAX_NAV_VERTS_PER_TILE})",
                    tile.verts.len()
                )));
            }
            if tile.polys.len() > MAX_NAV_POLYS_PER_TILE {
                return Err(NavMeshError::LimitExceeded(format!(
                    "tiles[{tile_idx}].polys count {} exceeds MAX_NAV_POLYS_PER_TILE \
                     ({MAX_NAV_POLYS_PER_TILE})",
                    tile.polys.len()
                )));
            }
            if tile.links.len() > MAX_NAV_LINKS_PER_TILE {
                return Err(NavMeshError::LimitExceeded(format!(
                    "tiles[{tile_idx}].links count {} exceeds MAX_NAV_LINKS_PER_TILE \
                     ({MAX_NAV_LINKS_PER_TILE})",
                    tile.links.len()
                )));
            }
            for (v_idx, &v) in tile.verts.iter().enumerate() {
                if !is_valid_vec3(v) {
                    return Err(NavMeshError::OutOfBounds(format!(
                        "tiles[{tile_idx}].verts[{v_idx}] {v:?} is invalid"
                    )));
                }
            }
            for (poly_idx, poly) in tile.polys.iter().enumerate() {
                if !(3..=MAX_NAV_VERTS_PER_POLY).contains(&poly.verts.len()) {
                    return Err(NavMeshError::InvalidGeometry(format!(
                        "tiles[{tile_idx}].polys[{poly_idx}] vertex count {} must be in \
                         3..={MAX_NAV_VERTS_PER_POLY}",
                        poly.verts.len()
                    )));
                }
                for &v_idx in &poly.verts {
                    if usize::from(v_idx) >= tile.verts.len() {
                        return Err(NavMeshError::InvalidIndex(format!(
                            "tiles[{tile_idx}].polys[{poly_idx}] vertex index {v_idx} >= {}",
                            tile.verts.len()
                        )));
                    }
                }
                validate_bounds3("poly", poly.mins, poly.maxs)?;
                if !is_valid_vec3(poly.center) {
                    return Err(NavMeshError::OutOfBounds(format!(
                        "tiles[{tile_idx}].polys[{poly_idx}].center {:?} is invalid",
                        poly.center
                    )));
                }
                if !poly.normal.is_finite()
                    || poly.normal.length_squared() <= 0.25
                    || poly.normal.z <= 0.0
                {
                    return Err(NavMeshError::InvalidGeometry(format!(
                        "tiles[{tile_idx}].polys[{poly_idx}].normal {:?} must be a finite upward \
                         normal",
                        poly.normal
                    )));
                }
                if !poly.clearance_radius.is_finite()
                    || poly.clearance_radius < 0.0
                    || poly.clearance_radius > EGW_HARD_COORD_BOUND
                {
                    return Err(NavMeshError::OutOfBounds(format!(
                        "tiles[{tile_idx}].polys[{poly_idx}].clearance_radius {} is invalid",
                        poly.clearance_radius
                    )));
                }
                let start = poly.first_link as usize;
                let end = start
                    .checked_add(usize::from(poly.link_count))
                    .ok_or_else(|| {
                        NavMeshError::InvalidIndex(format!(
                            "tiles[{tile_idx}].polys[{poly_idx}] link range overflow"
                        ))
                    })?;
                if end > tile.links.len() {
                    return Err(NavMeshError::InvalidIndex(format!(
                        "tiles[{tile_idx}].polys[{poly_idx}] links {start}..{end} exceed {}",
                        tile.links.len()
                    )));
                }
                for (l_off, link) in tile.links[start..end].iter().enumerate() {
                    if usize::from(link.edge) >= poly.verts.len() {
                        return Err(NavMeshError::InvalidIndex(format!(
                            "tiles[{tile_idx}].polys[{poly_idx}].links[{l_off}].edge {} >= {}",
                            link.edge,
                            poly.verts.len()
                        )));
                    }
                    self.validate_poly_ref(link.target, "portal link target")?;
                    if !is_valid_vec3(link.portal_left) || !is_valid_vec3(link.portal_right) {
                        return Err(NavMeshError::OutOfBounds(format!(
                            "tiles[{tile_idx}].polys[{poly_idx}].links[{l_off}] portal endpoints \
                             are invalid"
                        )));
                    }
                }
            }
        }

        for (i, link) in self.offmesh_links.iter().enumerate() {
            if !is_valid_vec3(link.start) || !is_valid_vec3(link.end) {
                return Err(NavMeshError::OutOfBounds(format!(
                    "offmesh_links[{i}] endpoints are invalid"
                )));
            }
            if !link.radius.is_finite() || link.radius <= 0.0 || link.radius > EGW_HARD_COORD_BOUND
            {
                return Err(NavMeshError::OutOfBounds(format!(
                    "offmesh_links[{i}].radius {} must be finite and positive",
                    link.radius
                )));
            }
            if let Some(r) = link.start_poly {
                self.validate_poly_ref(r, "offmesh start_poly")?;
            }
            if let Some(r) = link.end_poly {
                self.validate_poly_ref(r, "offmesh end_poly")?;
            }
        }

        Ok(())
    }

    fn validate_poly_ref(&self, r: NavPolyRef, context: &str) -> Result<(), NavMeshError> {
        let Some(tile) = self.tiles.get(usize::from(r.tile_idx)) else {
            return Err(NavMeshError::InvalidIndex(format!(
                "{context} tile_idx {} >= {}",
                r.tile_idx,
                self.tiles.len()
            )));
        };
        if usize::from(r.poly_idx) >= tile.polys.len() {
            return Err(NavMeshError::InvalidIndex(format!(
                "{context} poly_idx {} >= {} in tile {}",
                r.poly_idx,
                tile.polys.len(),
                r.tile_idx
            )));
        }
        Ok(())
    }

    /// Deterministically encode this validated navmesh into little-endian `ENAV1` binary bytes.
    pub fn encode(&self) -> Result<Vec<u8>, NavMeshError> {
        self.validate()?;

        let mut total_bytes = ENAV_HEADER_BYTES;
        for tile in &self.tiles {
            let mut tile_bytes = TILE_HEADER_BYTES;
            tile_bytes = tile_bytes.saturating_add(tile.verts.len().saturating_mul(VERT_BYTES));
            for poly in &tile.polys {
                let poly_bytes = 1 + poly.verts.len() * 2 + 48 + 4 + 4 + 4 + 2;
                tile_bytes = tile_bytes.saturating_add(poly_bytes);
            }
            tile_bytes = tile_bytes.saturating_add(tile.links.len().saturating_mul(LINK_BYTES));
            total_bytes = total_bytes.saturating_add(tile_bytes);
        }
        let offmesh_bytes = self.offmesh_links.len().saturating_mul(OFFMESH_BYTES);
        total_bytes = total_bytes.saturating_add(offmesh_bytes);
        if total_bytes > MAX_NAV_BYTES {
            return Err(NavMeshError::TooLarge {
                actual: total_bytes,
                max: MAX_NAV_BYTES,
            });
        }

        let mut out = Vec::with_capacity(total_bytes);
        out.extend_from_slice(&ENAV_MAGIC);
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&self.origin_xy[0].to_le_bytes());
        out.extend_from_slice(&self.origin_xy[1].to_le_bytes());
        out.extend_from_slice(&self.tile_size.to_le_bytes());
        out.extend_from_slice(&self.grid_dims[0].to_le_bytes());
        out.extend_from_slice(&self.grid_dims[1].to_le_bytes());
        out.extend_from_slice(&self.agent_radius.to_le_bytes());
        out.extend_from_slice(&self.agent_height.to_le_bytes());
        out.extend_from_slice(&self.agent_crouch_height.to_le_bytes());
        out.extend_from_slice(&self.max_step_height.to_le_bytes());
        push_vec3(&mut out, self.world_mins);
        push_vec3(&mut out, self.world_maxs);
        out.extend_from_slice(&(self.tiles.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.offmesh_links.len() as u32).to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes());

        for tile in &self.tiles {
            out.extend_from_slice(&tile.tx.to_le_bytes());
            out.extend_from_slice(&tile.ty.to_le_bytes());
            push_vec3(&mut out, tile.mins);
            push_vec3(&mut out, tile.maxs);
            out.extend_from_slice(&(tile.verts.len() as u32).to_le_bytes());
            out.extend_from_slice(&(tile.polys.len() as u32).to_le_bytes());
            out.extend_from_slice(&(tile.links.len() as u32).to_le_bytes());

            for &v in &tile.verts {
                push_vec3(&mut out, v);
            }
            for poly in &tile.polys {
                out.push(poly.verts.len() as u8);
                for &v_idx in &poly.verts {
                    out.extend_from_slice(&v_idx.to_le_bytes());
                }
                push_vec3(&mut out, poly.mins);
                push_vec3(&mut out, poly.maxs);
                push_vec3(&mut out, poly.center);
                push_vec3(&mut out, poly.normal);
                out.extend_from_slice(&poly.area_flags.to_le_bytes());
                out.extend_from_slice(&poly.clearance_radius.to_le_bytes());
                out.extend_from_slice(&poly.first_link.to_le_bytes());
                out.extend_from_slice(&poly.link_count.to_le_bytes());
            }
            for link in &tile.links {
                out.extend_from_slice(&link.target.tile_idx.to_le_bytes());
                out.extend_from_slice(&link.target.poly_idx.to_le_bytes());
                out.push(link.edge);
                push_vec3(&mut out, link.portal_left);
                push_vec3(&mut out, link.portal_right);
            }
        }

        for link in &self.offmesh_links {
            push_vec3(&mut out, link.start);
            push_vec3(&mut out, link.end);
            out.extend_from_slice(&link.radius.to_le_bytes());
            out.extend_from_slice(&link.area_flags.to_le_bytes());
            out.push(u8::from(link.bidirectional));
            push_opt_poly_ref(&mut out, link.start_poly);
            push_opt_poly_ref(&mut out, link.end_poly);
        }

        Ok(out)
    }

    /// Strictly decode and validate a binary `ENAV1` payload with bounded memory and zero panics
    /// on untrusted or fuzzed inputs.
    pub fn decode(bytes: &[u8]) -> Result<Self, NavMeshError> {
        if bytes.len() > MAX_NAV_BYTES {
            return Err(NavMeshError::TooLarge {
                actual: bytes.len(),
                max: MAX_NAV_BYTES,
            });
        }
        if bytes.len() < ENAV_HEADER_BYTES {
            return Err(NavMeshError::Truncated {
                context: "header",
                expected: ENAV_HEADER_BYTES,
                actual: bytes.len(),
            });
        }

        let mut reader = ByteReader::new(bytes);
        let magic = reader.read_bytes::<4>("magic")?;
        if magic != ENAV_MAGIC {
            return Err(NavMeshError::InvalidMagic(magic));
        }
        let version = reader.read_u32("version")?;
        if version != ENAV_FORMAT_VERSION {
            return Err(NavMeshError::UnsupportedVersion {
                found: version,
                expected: ENAV_FORMAT_VERSION,
            });
        }
        let origin_xy = [reader.read_f32("origin_x")?, reader.read_f32("origin_y")?];
        let tile_size = reader.read_f32("tile_size")?;
        let grid_dims = [reader.read_u16("grid_cols")?, reader.read_u16("grid_rows")?];
        let agent_radius = reader.read_f32("agent_radius")?;
        let agent_height = reader.read_f32("agent_height")?;
        let agent_crouch_height = reader.read_f32("agent_crouch_height")?;
        let max_step_height = reader.read_f32("max_step_height")?;
        let world_mins = reader.read_vec3("world_mins")?;
        let world_maxs = reader.read_vec3("world_maxs")?;
        let tile_count = reader.read_u32("tile_count")? as usize;
        let offmesh_count = reader.read_u32("offmesh_count")? as usize;
        let reserved_flags = reader.read_u32("reserved_flags")?;
        if reserved_flags != 0 {
            return Err(NavMeshError::InvalidGeometry(format!(
                "non-zero reserved header flags 0x{reserved_flags:08x}"
            )));
        }

        if tile_count > MAX_NAV_TILES {
            return Err(NavMeshError::LimitExceeded(format!(
                "tile count {tile_count} exceeds MAX_NAV_TILES ({MAX_NAV_TILES})"
            )));
        }
        if offmesh_count > MAX_NAV_OFFMESH_LINKS {
            return Err(NavMeshError::LimitExceeded(format!(
                "offmesh_links count {offmesh_count} exceeds MAX_NAV_OFFMESH_LINKS \
                 ({MAX_NAV_OFFMESH_LINKS})"
            )));
        }
        let min_tiles_bytes = tile_count.checked_mul(TILE_HEADER_BYTES).ok_or_else(|| {
            NavMeshError::LimitExceeded("tile header byte length overflow".to_owned())
        })?;
        let min_offmesh_bytes = offmesh_count.checked_mul(OFFMESH_BYTES).ok_or_else(|| {
            NavMeshError::LimitExceeded("offmesh byte length overflow".to_owned())
        })?;
        let min_needed = min_tiles_bytes
            .checked_add(min_offmesh_bytes)
            .ok_or_else(|| {
                NavMeshError::LimitExceeded("section byte length overflow".to_owned())
            })?;
        if reader.remaining() < min_needed {
            return Err(NavMeshError::Truncated {
                context: "tiles/offmesh sections",
                expected: min_needed,
                actual: reader.remaining(),
            });
        }

        let mut tiles = Vec::with_capacity(tile_count);
        for _ in 0..tile_count {
            tiles.push(decode_tile(&mut reader)?);
        }

        if reader.remaining() < min_offmesh_bytes {
            return Err(NavMeshError::Truncated {
                context: "offmesh_links",
                expected: min_offmesh_bytes,
                actual: reader.remaining(),
            });
        }
        let mut offmesh_links = Vec::with_capacity(offmesh_count);
        for _ in 0..offmesh_count {
            let start = reader.read_vec3("offmesh.start")?;
            let end = reader.read_vec3("offmesh.end")?;
            let radius = reader.read_f32("offmesh.radius")?;
            let area_flags = reader.read_u32("offmesh.area_flags")?;
            let bidir_byte = reader.read_u8("offmesh.bidirectional")?;
            let bidirectional = match bidir_byte {
                0 => false,
                1 => true,
                other => {
                    return Err(NavMeshError::InvalidGeometry(format!(
                        "invalid offmesh bidirectional flag {other} (expected 0 or 1)"
                    )));
                }
            };
            let start_poly = reader.read_opt_poly_ref("offmesh.start_poly")?;
            let end_poly = reader.read_opt_poly_ref("offmesh.end_poly")?;
            offmesh_links.push(NavOffMeshLink {
                start,
                end,
                radius,
                area_flags,
                bidirectional,
                start_poly,
                end_poly,
            });
        }

        if reader.remaining() != 0 {
            return Err(NavMeshError::TrailingBytes(reader.remaining()));
        }

        let mesh = Self {
            version,
            origin_xy,
            tile_size,
            grid_dims,
            agent_radius,
            agent_height,
            agent_crouch_height,
            max_step_height,
            world_mins,
            world_maxs,
            tiles,
            offmesh_links,
        };
        mesh.validate()?;
        Ok(mesh)
    }
}

fn decode_tile(reader: &mut ByteReader<'_>) -> Result<NavTile, NavMeshError> {
    let tx = reader.read_u16("tile.tx")?;
    let ty = reader.read_u16("tile.ty")?;
    let mins = reader.read_vec3("tile.mins")?;
    let maxs = reader.read_vec3("tile.maxs")?;
    let vert_count = reader.read_u32("tile.vert_count")? as usize;
    let poly_count = reader.read_u32("tile.poly_count")? as usize;
    let link_count = reader.read_u32("tile.link_count")? as usize;

    if vert_count > MAX_NAV_VERTS_PER_TILE {
        return Err(NavMeshError::LimitExceeded(format!(
            "tile vert count {vert_count} exceeds MAX_NAV_VERTS_PER_TILE \
             ({MAX_NAV_VERTS_PER_TILE})"
        )));
    }
    if poly_count > MAX_NAV_POLYS_PER_TILE {
        return Err(NavMeshError::LimitExceeded(format!(
            "tile poly count {poly_count} exceeds MAX_NAV_POLYS_PER_TILE \
             ({MAX_NAV_POLYS_PER_TILE})"
        )));
    }
    if link_count > MAX_NAV_LINKS_PER_TILE {
        return Err(NavMeshError::LimitExceeded(format!(
            "tile link count {link_count} exceeds MAX_NAV_LINKS_PER_TILE \
             ({MAX_NAV_LINKS_PER_TILE})"
        )));
    }

    let min_tile_payload = vert_count
        .checked_mul(VERT_BYTES)
        .and_then(|v| poly_count.checked_mul(MIN_POLY_BYTES)?.checked_add(v))
        .and_then(|v| link_count.checked_mul(LINK_BYTES)?.checked_add(v))
        .ok_or_else(|| {
            NavMeshError::LimitExceeded("tile payload byte length overflow".to_owned())
        })?;
    if reader.remaining() < min_tile_payload {
        return Err(NavMeshError::Truncated {
            context: "tile payload",
            expected: min_tile_payload,
            actual: reader.remaining(),
        });
    }

    let mut verts = Vec::with_capacity(vert_count);
    for _ in 0..vert_count {
        verts.push(reader.read_vec3("tile.vert")?);
    }

    let mut polys = Vec::with_capacity(poly_count);
    for _ in 0..poly_count {
        let vert_len = usize::from(reader.read_u8("poly.vert_len")?);
        if !(3..=MAX_NAV_VERTS_PER_POLY).contains(&vert_len) {
            return Err(NavMeshError::InvalidGeometry(format!(
                "poly vertex count {vert_len} must be in 3..={MAX_NAV_VERTS_PER_POLY}"
            )));
        }
        let mut poly_verts = NavPolyVerts::new();
        for _ in 0..vert_len {
            poly_verts.push(reader.read_u16("poly.vert_idx")?);
        }
        let p_mins = reader.read_vec3("poly.mins")?;
        let p_maxs = reader.read_vec3("poly.maxs")?;
        let center = reader.read_vec3("poly.center")?;
        let normal = reader.read_vec3("poly.normal")?;
        let area_flags = reader.read_u32("poly.area_flags")?;
        let clearance_radius = reader.read_f32("poly.clearance_radius")?;
        let first_link = reader.read_u32("poly.first_link")?;
        let poly_link_count = reader.read_u16("poly.link_count")?;
        polys.push(NavPoly {
            verts: poly_verts,
            mins: p_mins,
            maxs: p_maxs,
            center,
            normal,
            area_flags,
            clearance_radius,
            first_link,
            link_count: poly_link_count,
        });
    }

    let mut links = Vec::with_capacity(link_count);
    for _ in 0..link_count {
        let target_tile = reader.read_u16("link.target_tile")?;
        let target_poly = reader.read_u16("link.target_poly")?;
        let edge = reader.read_u8("link.edge")?;
        let portal_left = reader.read_vec3("link.portal_left")?;
        let portal_right = reader.read_vec3("link.portal_right")?;
        links.push(NavLink {
            target: NavPolyRef::new(target_tile, target_poly),
            edge,
            portal_left,
            portal_right,
        });
    }

    Ok(NavTile {
        tx,
        ty,
        mins,
        maxs,
        verts,
        polys,
        links,
    })
}

#[inline]
fn is_valid_coord(v: f32) -> bool {
    v.is_finite() && (-EGW_HARD_COORD_BOUND..=EGW_HARD_COORD_BOUND).contains(&v)
}

#[inline]
fn is_valid_vec3(v: Vec3) -> bool {
    is_valid_coord(v.x) && is_valid_coord(v.y) && is_valid_coord(v.z)
}

fn validate_bounds3(label: &str, mins: Vec3, maxs: Vec3) -> Result<(), NavMeshError> {
    if !is_valid_vec3(mins) || !is_valid_vec3(maxs) {
        return Err(NavMeshError::OutOfBounds(format!(
            "{label} bounds [{mins:?}, {maxs:?}] exceed hard coordinate bound \
             ±{EGW_HARD_COORD_BOUND}"
        )));
    }
    if mins.x > maxs.x || mins.y > maxs.y || mins.z > maxs.z {
        return Err(NavMeshError::OutOfBounds(format!(
            "{label} bounds are inverted: mins={mins:?} > maxs={maxs:?}"
        )));
    }
    Ok(())
}

#[inline]
fn push_vec3(buf: &mut Vec<u8>, v: Vec3) {
    buf.extend_from_slice(&v.x.to_le_bytes());
    buf.extend_from_slice(&v.y.to_le_bytes());
    buf.extend_from_slice(&v.z.to_le_bytes());
}

#[inline]
fn push_opt_poly_ref(buf: &mut Vec<u8>, r: Option<NavPolyRef>) {
    match r {
        Some(p) => {
            buf.extend_from_slice(&p.tile_idx.to_le_bytes());
            buf.extend_from_slice(&p.poly_idx.to_le_bytes());
        }
        None => {
            buf.extend_from_slice(&SENTINEL_POLY_REF.to_le_bytes());
            buf.extend_from_slice(&SENTINEL_POLY_REF.to_le_bytes());
        }
    }
}

struct ByteReader<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> ByteReader<'a> {
    const fn new(data: &'a [u8]) -> Self {
        Self { data, offset: 0 }
    }

    const fn remaining(&self) -> usize {
        self.data.len() - self.offset
    }

    fn read_bytes<const N: usize>(
        &mut self,
        context: &'static str,
    ) -> Result<[u8; N], NavMeshError> {
        let end = self.offset.checked_add(N).ok_or(NavMeshError::Truncated {
            context,
            expected: N,
            actual: self.remaining(),
        })?;
        let slice = self
            .data
            .get(self.offset..end)
            .ok_or(NavMeshError::Truncated {
                context,
                expected: N,
                actual: self.remaining(),
            })?;
        self.offset = end;
        let mut out = [0_u8; N];
        out.copy_from_slice(slice);
        Ok(out)
    }

    fn read_u8(&mut self, context: &'static str) -> Result<u8, NavMeshError> {
        Ok(self.read_bytes::<1>(context)?[0])
    }

    fn read_u16(&mut self, context: &'static str) -> Result<u16, NavMeshError> {
        Ok(u16::from_le_bytes(self.read_bytes::<2>(context)?))
    }

    fn read_u32(&mut self, context: &'static str) -> Result<u32, NavMeshError> {
        Ok(u32::from_le_bytes(self.read_bytes::<4>(context)?))
    }

    fn read_f32(&mut self, context: &'static str) -> Result<f32, NavMeshError> {
        Ok(f32::from_le_bytes(self.read_bytes::<4>(context)?))
    }

    fn read_vec3(&mut self, context: &'static str) -> Result<Vec3, NavMeshError> {
        let x = self.read_f32(context)?;
        let y = self.read_f32(context)?;
        let z = self.read_f32(context)?;
        Ok(Vec3::new(x, y, z))
    }

    fn read_opt_poly_ref(
        &mut self,
        context: &'static str,
    ) -> Result<Option<NavPolyRef>, NavMeshError> {
        let tile_idx = self.read_u16(context)?;
        let poly_idx = self.read_u16(context)?;
        if tile_idx == SENTINEL_POLY_REF && poly_idx == SENTINEL_POLY_REF {
            Ok(None)
        } else if tile_idx == SENTINEL_POLY_REF || poly_idx == SENTINEL_POLY_REF {
            Err(NavMeshError::InvalidIndex(format!(
                "{context} has partial sentinel ({tile_idx}, {poly_idx})"
            )))
        } else {
            Ok(Some(NavPolyRef::new(tile_idx, poly_idx)))
        }
    }
}

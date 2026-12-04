//! `EGWB` binary sidecar (`maps/<name>.egwbin`) holding the bulk arrays of an [`EgwManifest`].
//!
//! Large ETGold Worlds carry tens of thousands of prop instances and convex collision brushes.
//! As TOML text each brush costs well over a kilobyte, which pushed the `.egw` manifest towards
//! [`MAX_EGW_MANIFEST_BYTES`](super::MAX_EGW_MANIFEST_BYTES). ETGold's pack writers therefore move
//! [`EgwManifest::instances`] and [`EgwManifest::collision_brushes`] into this compact
//! little-endian companion and leave both arrays empty in the TOML. Both client and server load
//! it through [`EgwManifest::load_from_vfs`] / [`EgwManifest::parse_with_sidecar`], so every
//! consumer still sees fully populated arrays.
//!
//! Binary layout (version 1, all integers and floats little-endian, no padding):
//!
//! ```text
//! header (24 bytes)
//!   [0..4]   magic "EGWB"
//!   [4..8]   u32 version (EGWBIN_VERSION = 1)
//!   [8..12]  u32 flags (reserved, must be 0)
//!   [12..16] u32 string_count   (model path string table)
//!   [16..20] u32 instance_count (<= MAX_EGW_INSTANCES)
//!   [20..24] u32 brush_count    (<= MAX_EGW_BRUSHES)
//! string table: string_count x { u32 byte_len (1..=256), UTF-8 bytes }
//! instances: instance_count x (48 bytes + 8 per LOD)
//!   u32 model_path string index
//!   f32 x3 origin, f32 x3 angles_deg (pitch, yaw, roll), f32 scale
//!   u32 flags: bit 0 = gameplay_occluder, bit 1 = hlod_cluster present (other bits 0)
//!   u32 hlod_cluster (0 when absent)
//!   i32 portal_area
//!   u32 lod_count (<= MAX_EGW_LODS_PER_INSTANCE)
//!   lod_count x { f32 max_distance, u32 model_path string index }
//! brushes: brush_count x (32 bytes + 20 per plane)
//!   f32 x3 mins, f32 x3 maxs, u32 contents
//!   u32 plane_count (<= MAX_EGW_PLANES_PER_BRUSH)
//!   plane_count x { f32 x3 normal, f32 dist, u32 surface_flags }
//! end of file (trailing bytes are rejected)
//! ```
//!
//! **Merge rule:** when a manifest has both a sidecar and TOML-inline entries, the sidecar entries
//! come first and the TOML-inline entries are appended after them. Writers compile `.egwsurf`
//! brush indices against the sidecar order, so those indices stay valid, and a hand-added inline
//! brush or instance still loads. The merged totals must stay within the normal `MAX_EGW_*` caps.
//!
//! Decoding never panics and never allocates more than the buffer can back: every count is
//! checked against its cap and against the bytes that remain before anything is reserved.

use super::{
    EgwBrushPlane, EgwCollisionBrush, EgwError, EgwInstance, EgwLodEntry, EgwManifest,
    MAX_EGW_BRUSHES, MAX_EGW_INSTANCES, MAX_EGW_LODS_PER_INSTANCE, MAX_EGW_MANIFEST_BYTES,
    MAX_EGW_PLANES_PER_BRUSH, resolve_egw_vfs_path,
};

/// Magic bytes of the `.egwbin` binary manifest sidecar.
pub const EGWBIN_MAGIC: [u8; 4] = *b"EGWB";

/// Supported `.egwbin` sidecar format version.
pub const EGWBIN_VERSION: u32 = 1;

/// Maximum accepted `.egwbin` sidecar size in bytes (256 MiB, the VFS `.pk3` entry cap).
pub const MAX_EGWBIN_BYTES: usize = 256 * 1024 * 1024;

/// Maximum byte length of one string-table entry (a VFS model path).
pub const MAX_EGWBIN_STRING_BYTES: usize = 256;

/// Maximum string-table entries: every LOD0 and LOD path of every instance distinct.
const MAX_EGWBIN_STRINGS: usize = MAX_EGW_INSTANCES * (1 + MAX_EGW_LODS_PER_INSTANCE);

const HEADER_BYTES: usize = 24;
const MIN_STRING_RECORD_BYTES: usize = 4 + 1;
const INSTANCE_RECORD_BYTES: usize = 48;
const LOD_RECORD_BYTES: usize = 8;
const BRUSH_RECORD_BYTES: usize = 32;
const PLANE_RECORD_BYTES: usize = 20;

const INSTANCE_FLAG_OCCLUDER: u32 = 1 << 0;
const INSTANCE_FLAG_HLOD: u32 = 1 << 1;
const INSTANCE_KNOWN_FLAGS: u32 = INSTANCE_FLAG_OCCLUDER | INSTANCE_FLAG_HLOD;

/// Decoded contents of a `.egwbin` sidecar.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EgwBinarySidecar {
    /// Static prop instances, in manifest order.
    pub instances: Vec<EgwInstance>,
    /// World collision brushes, in manifest order (`.egwsurf` indices refer to this order).
    pub collision_brushes: Vec<EgwCollisionBrush>,
}

impl EgwBinarySidecar {
    /// Encode `instances` and `collision_brushes` into an `EGWB` sidecar.
    ///
    /// Fails when a count exceeds its `MAX_EGW_*` cap or a model path is empty or longer than
    /// [`MAX_EGWBIN_STRING_BYTES`]. Values are stored bit-exact; range validation is left to
    /// [`EgwManifest::validate`] at load time.
    pub fn encode(
        instances: &[EgwInstance],
        collision_brushes: &[EgwCollisionBrush],
    ) -> Result<Vec<u8>, EgwError> {
        if instances.len() > MAX_EGW_INSTANCES {
            return Err(EgwError::LimitExceeded(format!(
                "egwbin instance count {} exceeds MAX_EGW_INSTANCES ({MAX_EGW_INSTANCES})",
                instances.len()
            )));
        }
        if collision_brushes.len() > MAX_EGW_BRUSHES {
            return Err(EgwError::LimitExceeded(format!(
                "egwbin brush count {} exceeds MAX_EGW_BRUSHES ({MAX_EGW_BRUSHES})",
                collision_brushes.len()
            )));
        }

        let mut strings: Vec<&str> = Vec::new();
        let mut string_index: std::collections::HashMap<&str, u32> =
            std::collections::HashMap::new();

        // Build the string table in first-seen order.
        for inst in instances {
            for path in std::iter::once(inst.model_path.as_str())
                .chain(inst.lod_models.iter().map(|l| l.model_path.as_str()))
            {
                if path.is_empty() || path.len() > MAX_EGWBIN_STRING_BYTES {
                    return Err(EgwError::LimitExceeded(format!(
                        "egwbin model path '{path}' must be 1..={MAX_EGWBIN_STRING_BYTES} bytes"
                    )));
                }
                if let std::collections::hash_map::Entry::Vacant(entry) = string_index.entry(path) {
                    let idx = u32::try_from(strings.len()).map_err(|_| {
                        EgwError::LimitExceeded("egwbin string table overflow".to_owned())
                    })?;
                    entry.insert(idx);
                    strings.push(path);
                }
            }
            if inst.lod_models.len() > MAX_EGW_LODS_PER_INSTANCE {
                return Err(EgwError::LimitExceeded(format!(
                    "egwbin instance '{}' has {} LODs (limit {MAX_EGW_LODS_PER_INSTANCE})",
                    inst.model_path,
                    inst.lod_models.len()
                )));
            }
        }

        let plane_total: usize = collision_brushes.iter().map(|b| b.planes.len()).sum();
        let lod_total: usize = instances.iter().map(|i| i.lod_models.len()).sum();
        let string_bytes: usize = strings.iter().map(|s| 4 + s.len()).sum();
        let mut out = Vec::with_capacity(
            HEADER_BYTES
                + string_bytes
                + instances.len() * INSTANCE_RECORD_BYTES
                + lod_total * LOD_RECORD_BYTES
                + collision_brushes.len() * BRUSH_RECORD_BYTES
                + plane_total * PLANE_RECORD_BYTES,
        );

        out.extend_from_slice(&EGWBIN_MAGIC);
        put_u32(&mut out, EGWBIN_VERSION);
        put_u32(&mut out, 0);
        put_u32(&mut out, len_u32(strings.len())?);
        put_u32(&mut out, len_u32(instances.len())?);
        put_u32(&mut out, len_u32(collision_brushes.len())?);

        for s in &strings {
            put_u32(&mut out, len_u32(s.len())?);
            out.extend_from_slice(s.as_bytes());
        }

        for inst in instances {
            put_u32(&mut out, string_index[inst.model_path.as_str()]);
            put_f32s(&mut out, &inst.origin);
            put_f32s(&mut out, &inst.angles_deg);
            put_f32(&mut out, inst.scale);
            let mut flags = 0u32;
            if inst.gameplay_occluder {
                flags |= INSTANCE_FLAG_OCCLUDER;
            }
            if inst.hlod_cluster.is_some() {
                flags |= INSTANCE_FLAG_HLOD;
            }
            put_u32(&mut out, flags);
            put_u32(&mut out, inst.hlod_cluster.unwrap_or(0));
            out.extend_from_slice(&inst.portal_area.to_le_bytes());
            put_u32(&mut out, len_u32(inst.lod_models.len())?);
            for lod in &inst.lod_models {
                put_f32(&mut out, lod.max_distance);
                put_u32(&mut out, string_index[lod.model_path.as_str()]);
            }
        }

        for brush in collision_brushes {
            if brush.planes.len() > MAX_EGW_PLANES_PER_BRUSH {
                return Err(EgwError::LimitExceeded(format!(
                    "egwbin brush has {} planes (limit {MAX_EGW_PLANES_PER_BRUSH})",
                    brush.planes.len()
                )));
            }
            put_f32s(&mut out, &brush.mins);
            put_f32s(&mut out, &brush.maxs);
            put_u32(&mut out, brush.contents);
            put_u32(&mut out, len_u32(brush.planes.len())?);
            for plane in &brush.planes {
                put_f32s(&mut out, &plane.normal);
                put_f32(&mut out, plane.dist);
                put_u32(&mut out, plane.surface_flags);
            }
        }

        if out.len() > MAX_EGWBIN_BYTES {
            return Err(EgwError::LimitExceeded(format!(
                "egwbin sidecar {} bytes exceeds MAX_EGWBIN_BYTES ({MAX_EGWBIN_BYTES})",
                out.len()
            )));
        }
        Ok(out)
    }

    /// Decode an `EGWB` sidecar without panicking or over-allocating on hostile input.
    ///
    /// Checks magic, version, reserved flags, every count against its `MAX_EGW_*` cap and the
    /// remaining buffer, string-table indices, UTF-8, and that no trailing bytes remain.
    pub fn decode(bytes: &[u8]) -> Result<Self, EgwError> {
        if bytes.len() > MAX_EGWBIN_BYTES {
            return Err(EgwError::LimitExceeded(format!(
                "egwbin sidecar {} bytes exceeds MAX_EGWBIN_BYTES ({MAX_EGWBIN_BYTES})",
                bytes.len()
            )));
        }
        let mut r = Reader { bytes, pos: 0 };
        if r.take(4)? != EGWBIN_MAGIC {
            return Err(EgwError::Parse("invalid egwbin magic bytes".to_owned()));
        }
        if r.u32()? != EGWBIN_VERSION {
            return Err(EgwError::UnsupportedVersion);
        }
        if r.u32()? != 0 {
            return Err(EgwError::Parse(
                "egwbin reserved header flags must be 0".to_owned(),
            ));
        }
        let string_count = r.u32()? as usize;
        let instance_count = r.u32()? as usize;
        let brush_count = r.u32()? as usize;
        check_count("string", string_count, MAX_EGWBIN_STRINGS)?;
        check_count("instance", instance_count, MAX_EGW_INSTANCES)?;
        check_count("brush", brush_count, MAX_EGW_BRUSHES)?;

        r.ensure_records("string", string_count, MIN_STRING_RECORD_BYTES)?;
        let mut strings = Vec::with_capacity(string_count);
        for idx in 0..string_count {
            let len = r.u32()? as usize;
            if len == 0 || len > MAX_EGWBIN_STRING_BYTES {
                return Err(EgwError::Parse(format!(
                    "egwbin string {idx} length {len} outside 1..={MAX_EGWBIN_STRING_BYTES}"
                )));
            }
            let raw = r.take(len)?;
            let s = std::str::from_utf8(raw)
                .map_err(|err| EgwError::Parse(format!("egwbin string {idx} not UTF-8: {err}")))?;
            strings.push(s);
        }
        let string_at = |idx: u32| -> Result<String, EgwError> {
            strings
                .get(idx as usize)
                .map(|s| (*s).to_owned())
                .ok_or_else(|| {
                    EgwError::Parse(format!(
                        "egwbin string index {idx} out of range ({} strings)",
                        strings.len()
                    ))
                })
        };

        r.ensure_records("instance", instance_count, INSTANCE_RECORD_BYTES)?;
        let mut instances = Vec::with_capacity(instance_count);
        for idx in 0..instance_count {
            let model_path = string_at(r.u32()?)?;
            let origin = r.vec3()?;
            let angles_deg = r.vec3()?;
            let scale = r.f32()?;
            let flags = r.u32()?;
            if flags & !INSTANCE_KNOWN_FLAGS != 0 {
                return Err(EgwError::Parse(format!(
                    "egwbin instance {idx} has unknown flags {flags:#x}"
                )));
            }
            let hlod = r.u32()?;
            let portal_area = r.i32()?;
            let lod_count = r.u32()? as usize;
            if lod_count > MAX_EGW_LODS_PER_INSTANCE {
                return Err(EgwError::LimitExceeded(format!(
                    "egwbin instance {idx} LOD count {lod_count} exceeds \
                     MAX_EGW_LODS_PER_INSTANCE ({MAX_EGW_LODS_PER_INSTANCE})"
                )));
            }
            r.ensure_records("LOD", lod_count, LOD_RECORD_BYTES)?;
            let mut lod_models = Vec::with_capacity(lod_count);
            for _ in 0..lod_count {
                let max_distance = r.f32()?;
                let model_path = string_at(r.u32()?)?;
                lod_models.push(EgwLodEntry {
                    max_distance,
                    model_path,
                });
            }
            instances.push(EgwInstance {
                model_path,
                origin,
                angles_deg,
                scale,
                hlod_cluster: (flags & INSTANCE_FLAG_HLOD != 0).then_some(hlod),
                gameplay_occluder: flags & INSTANCE_FLAG_OCCLUDER != 0,
                portal_area,
                lod_models,
            });
        }

        r.ensure_records("brush", brush_count, BRUSH_RECORD_BYTES)?;
        let mut collision_brushes = Vec::with_capacity(brush_count);
        for idx in 0..brush_count {
            let mins = r.vec3()?;
            let maxs = r.vec3()?;
            let contents = r.u32()?;
            let plane_count = r.u32()? as usize;
            if plane_count > MAX_EGW_PLANES_PER_BRUSH {
                return Err(EgwError::LimitExceeded(format!(
                    "egwbin brush {idx} plane count {plane_count} exceeds \
                     MAX_EGW_PLANES_PER_BRUSH ({MAX_EGW_PLANES_PER_BRUSH})"
                )));
            }
            r.ensure_records("plane", plane_count, PLANE_RECORD_BYTES)?;
            let mut planes = Vec::with_capacity(plane_count);
            for _ in 0..plane_count {
                let normal = r.vec3()?;
                let dist = r.f32()?;
                let surface_flags = r.u32()?;
                planes.push(EgwBrushPlane {
                    normal,
                    dist,
                    surface_flags,
                });
            }
            collision_brushes.push(EgwCollisionBrush {
                mins,
                maxs,
                contents,
                planes,
            });
        }

        if r.pos != bytes.len() {
            return Err(EgwError::Parse(format!(
                "egwbin has {} trailing bytes",
                bytes.len() - r.pos
            )));
        }
        Ok(Self {
            instances,
            collision_brushes,
        })
    }
}

impl EgwManifest {
    /// VFS path of the binary sidecar of map `map_name` (`maps/<name>.egwbin`).
    #[must_use]
    pub fn sidecar_vfs_path(map_name: &str) -> String {
        let egw = resolve_egw_vfs_path(map_name);
        let stem = egw.strip_suffix(".egw").unwrap_or(&egw);
        format!("{stem}.egwbin")
    }

    /// Serialize as ETGold's pack writers ship it: TOML with `instances` and `collision_brushes`
    /// left empty, plus the `EGWB` sidecar bytes holding them.
    ///
    /// The sidecar is `None` when both arrays are empty; the TOML is then the full manifest.
    pub fn to_split_files(&self) -> Result<(String, Option<Vec<u8>>), EgwError> {
        if self.instances.is_empty() && self.collision_brushes.is_empty() {
            return Ok((self.to_manifest_string()?, None));
        }
        let sidecar = EgwBinarySidecar::encode(&self.instances, &self.collision_brushes)?;
        let light = Self {
            instances: Vec::new(),
            collision_brushes: Vec::new(),
            ..self.clone()
        };
        Ok((light.to_manifest_string()?, Some(sidecar)))
    }

    /// Parse an `.egw` TOML manifest, merge its optional `.egwbin` sidecar, and validate the
    /// result.
    ///
    /// Sidecar entries come first; TOML-inline `instances` / `collision_brushes` are appended
    /// after them (see the module docs). With `sidecar == None` this equals [`Self::parse`].
    pub fn parse_with_sidecar(text: &str, sidecar: Option<&[u8]>) -> Result<Self, EgwError> {
        let Some(sidecar) = sidecar else {
            return Self::parse(text);
        };
        if text.len() > MAX_EGW_MANIFEST_BYTES {
            return Err(EgwError::TooLarge);
        }
        let mut manifest: Self =
            toml::from_str(text).map_err(|err| EgwError::Parse(err.to_string()))?;
        let bin = EgwBinarySidecar::decode(sidecar)?;
        if !manifest.instances.is_empty() || !manifest.collision_brushes.is_empty() {
            tracing::warn!(
                map = %manifest.name,
                inline_instances = manifest.instances.len(),
                inline_brushes = manifest.collision_brushes.len(),
                "egw manifest has both an .egwbin sidecar and TOML-inline instances/brushes; \
                 appending the inline entries after the sidecar's"
            );
        }
        manifest.instances = merge_front(bin.instances, manifest.instances);
        manifest.collision_brushes = merge_front(bin.collision_brushes, manifest.collision_brushes);
        manifest.validate()?;
        Ok(manifest)
    }
}

/// `front` followed by `back`, reusing `front`'s allocation.
fn merge_front<T>(mut front: Vec<T>, back: Vec<T>) -> Vec<T> {
    if front.is_empty() {
        return back;
    }
    front.extend(back);
    front
}

fn check_count(label: &str, count: usize, cap: usize) -> Result<(), EgwError> {
    if count > cap {
        return Err(EgwError::LimitExceeded(format!(
            "egwbin {label} count {count} exceeds limit ({cap})"
        )));
    }
    Ok(())
}

fn len_u32(len: usize) -> Result<u32, EgwError> {
    u32::try_from(len).map_err(|_| EgwError::LimitExceeded("egwbin length overflow".to_owned()))
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_f32(out: &mut Vec<u8>, v: f32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_f32s(out: &mut Vec<u8>, v: &[f32; 3]) {
    for &c in v {
        put_f32(out, c);
    }
}

/// Bounds-checked little-endian cursor.
struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], EgwError> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&end| end <= self.bytes.len())
            .ok_or_else(|| {
                EgwError::Parse(format!(
                    "egwbin truncated: need {n} bytes at offset {}, {} left",
                    self.pos,
                    self.remaining()
                ))
            })?;
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn array4(&mut self) -> Result<[u8; 4], EgwError> {
        let s = self.take(4)?;
        Ok([s[0], s[1], s[2], s[3]])
    }

    fn u32(&mut self) -> Result<u32, EgwError> {
        self.array4().map(u32::from_le_bytes)
    }

    fn i32(&mut self) -> Result<i32, EgwError> {
        self.array4().map(i32::from_le_bytes)
    }

    fn f32(&mut self) -> Result<f32, EgwError> {
        self.array4().map(f32::from_le_bytes)
    }

    fn vec3(&mut self) -> Result<[f32; 3], EgwError> {
        Ok([self.f32()?, self.f32()?, self.f32()?])
    }

    /// Fail unless `count` records of at least `min_bytes` each fit in the remaining buffer, so
    /// a hostile count can never drive a large up-front allocation.
    fn ensure_records(&self, label: &str, count: usize, min_bytes: usize) -> Result<(), EgwError> {
        let need = count.checked_mul(min_bytes).ok_or_else(|| {
            EgwError::LimitExceeded(format!("egwbin {label} byte count overflow"))
        })?;
        if need > self.remaining() {
            return Err(EgwError::Parse(format!(
                "egwbin truncated: {count} {label} records need at least {need} bytes, {} left",
                self.remaining()
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> (Vec<EgwInstance>, Vec<EgwCollisionBrush>) {
        let instances = vec![
            EgwInstance {
                model_path: "models/a.glb".to_owned(),
                origin: [1.0, 2.0, 3.0],
                angles_deg: [0.0, 90.0, 0.0],
                scale: 1.5,
                hlod_cluster: Some(7),
                gameplay_occluder: true,
                portal_area: -1,
                lod_models: vec![EgwLodEntry {
                    max_distance: 2048.0,
                    model_path: "models/a_lod1.glb".to_owned(),
                }],
            },
            EgwInstance {
                model_path: "models/a.glb".to_owned(),
                origin: [-5.0, 0.0, 8.0],
                angles_deg: [0.0; 3],
                scale: 1.0,
                hlod_cluster: None,
                gameplay_occluder: false,
                portal_area: 3,
                lod_models: Vec::new(),
            },
        ];
        let brushes = vec![EgwCollisionBrush {
            mins: [-8.0; 3],
            maxs: [8.0; 3],
            contents: 1,
            planes: vec![EgwBrushPlane {
                normal: [0.0, 0.0, 1.0],
                dist: 8.0,
                surface_flags: 0x40,
            }],
        }];
        (instances, brushes)
    }

    #[test]
    fn roundtrip_is_exact() {
        let (instances, brushes) = sample();
        let bytes = EgwBinarySidecar::encode(&instances, &brushes).expect("encode");
        let decoded = EgwBinarySidecar::decode(&bytes).expect("decode");
        assert_eq!(decoded.instances, instances);
        assert_eq!(decoded.collision_brushes, brushes);
    }

    #[test]
    fn every_truncation_is_an_error() {
        let (instances, brushes) = sample();
        let bytes = EgwBinarySidecar::encode(&instances, &brushes).expect("encode");
        for len in 0..bytes.len() {
            assert!(
                EgwBinarySidecar::decode(&bytes[..len]).is_err(),
                "len {len}"
            );
        }
        let mut long = bytes.clone();
        long.push(0);
        assert!(EgwBinarySidecar::decode(&long).is_err());
    }

    #[test]
    fn hostile_counts_are_rejected_without_allocation() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&EGWBIN_MAGIC);
        for v in [EGWBIN_VERSION, 0, 0, 0, MAX_EGW_BRUSHES as u32] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        assert!(EgwBinarySidecar::decode(&bytes).is_err());
        let mut huge = bytes.clone();
        huge[20..24].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(
            EgwBinarySidecar::decode(&huge),
            Err(EgwError::LimitExceeded(_))
        ));
    }

    #[test]
    fn bad_string_index_is_rejected() {
        let (instances, brushes) = sample();
        let mut bytes = EgwBinarySidecar::encode(&instances, &brushes).expect("encode");
        // First instance record starts after the header and the two-string table.
        let first_instance = HEADER_BYTES + (4 + "models/a.glb".len()) + (4 + 17);
        bytes[first_instance..first_instance + 4].copy_from_slice(&99u32.to_le_bytes());
        assert!(EgwBinarySidecar::decode(&bytes).is_err());
    }

    #[test]
    fn split_files_roundtrip_through_parse_with_sidecar() {
        let (instances, brushes) = sample();
        let manifest = EgwManifest {
            instances,
            collision_brushes: brushes,
            ..toml::from_str::<EgwManifest>(
                "version = 1\nname = \"t\"\nworld_mins = [-64.0, -64.0, -64.0]\n\
                 world_maxs = [64.0, 64.0, 64.0]\n",
            )
            .expect("minimal manifest")
        };
        let (toml_text, sidecar) = manifest.to_split_files().expect("split");
        let sidecar = sidecar.expect("sidecar emitted");
        let bare = EgwManifest::parse(&toml_text).expect("bare toml parses");
        assert!(bare.instances.is_empty() && bare.collision_brushes.is_empty());
        let full = EgwManifest::parse_with_sidecar(&toml_text, Some(&sidecar)).expect("merged");
        assert_eq!(full, manifest);
        assert_eq!(
            EgwManifest::sidecar_vfs_path("iron_valley"),
            "maps/iron_valley.egwbin"
        );
    }
}

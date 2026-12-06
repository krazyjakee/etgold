//! Validation rules for untrusted `.vehicle.toml` definitions.

use std::collections::BTreeSet;

use super::schema::{
    VehicleAudioDef, VehicleBuoyancyDef, VehicleDefinition, VehicleEffectsDef, VehicleHandlingDef,
    VehicleHealthDef, VehicleHullDef, VehicleRenderDef, VehicleSeatDef, VehicleSuspensionDef,
    VehicleWeaponFireMode, VehicleWeaponsDef,
};
use super::{
    MAX_CUSTOM_VEHICLE_WEAPONS, MAX_HULL_COLLISION_BOXES, MAX_HULL_EXTENT, MAX_LOCAL_COORD,
    MAX_MASS_KG, MAX_SUSPENSION_PROBES, MAX_VEHICLE_DISPLAY_NAME_LEN, MAX_VEHICLE_HEALTH,
    MAX_VEHICLE_NAME_LEN, MAX_VEHICLE_NODE_NAMES, MAX_VEHICLE_TAG_LEN, MAX_VEHICLE_VFS_PATH_LEN,
    MAX_WEAPON_BURST_COUNT, MAX_WEAPON_CLIP_SIZE, MAX_WEAPON_GRAVITY_SCALE, MAX_WEAPON_SPREAD_DEG,
    MIN_HULL_EXTENT, MIN_MASS_KG, MIN_SUSPENSION_PROBES, VEHICLE_DEF_SCHEMA_VERSION,
    VehicleDefError,
};
use crate::vehicle::{MAX_VEHICLE_SEATS, VehicleType};

impl VehicleDefinition {
    /// Validate all fields of this definition against untrusted-input bounds.
    ///
    /// # Errors
    /// Returns [`VehicleDefError::Validation`] if any field is out of range or malformed.
    pub fn validate(&self) -> Result<(), VehicleDefError> {
        if self.schema_version != VEHICLE_DEF_SCHEMA_VERSION {
            return Err(VehicleDefError::Validation(format!(
                "unsupported schema_version {} (expected {VEHICLE_DEF_SCHEMA_VERSION})",
                self.schema_version
            )));
        }
        validate_vehicle_name(&self.name).map_err(VehicleDefError::Validation)?;
        if self.display_name.is_empty()
            || self.display_name.len() > MAX_VEHICLE_DISPLAY_NAME_LEN
            || !self
                .display_name
                .bytes()
                .all(|b| b.is_ascii_graphic() || b == b' ')
        {
            return Err(VehicleDefError::Validation(format!(
                "display_name must be 1..={MAX_VEHICLE_DISPLAY_NAME_LEN} printable ASCII chars"
            )));
        }

        if let Some(archetype) = self.archetype.as_deref()
            && VehicleType::parse(archetype).is_none()
        {
            return Err(VehicleDefError::Validation(format!(
                "archetype '{archetype}' must be \"tank\" or \"transport_truck\""
            )));
        }
        if let Some(role) = self.role.as_deref() {
            validate_vehicle_name(role)
                .map_err(|e| VehicleDefError::Validation(format!("role: {e}")))?;
        }

        validate_hull(&self.hull).map_err(VehicleDefError::Validation)?;
        validate_handling(&self.handling).map_err(VehicleDefError::Validation)?;
        if let Some(buoyancy) = &self.buoyancy {
            validate_buoyancy(buoyancy).map_err(VehicleDefError::Validation)?;
        }
        validate_suspension(&self.suspension).map_err(VehicleDefError::Validation)?;
        validate_health(&self.health).map_err(VehicleDefError::Validation)?;
        validate_weapons(&self.weapons).map_err(VehicleDefError::Validation)?;
        validate_seats(&self.seats, &self.weapons).map_err(VehicleDefError::Validation)?;
        validate_render(&self.render).map_err(VehicleDefError::Validation)?;
        validate_audio(&self.audio).map_err(VehicleDefError::Validation)?;
        validate_effects(&self.effects).map_err(VehicleDefError::Validation)?;
        Ok(())
    }
}

fn check_finite_range(name: &str, v: f32, min: f32, max: f32) -> Result<(), String> {
    if v.is_finite() && (min..=max).contains(&v) {
        Ok(())
    } else {
        Err(format!(
            "{name} must be finite and in {min}..={max}, got {v}"
        ))
    }
}

fn check_local_vec3(name: &str, v: [f32; 3]) -> Result<(), String> {
    for (axis, val) in v.iter().enumerate() {
        if !val.is_finite() || !(-MAX_LOCAL_COORD..=MAX_LOCAL_COORD).contains(val) {
            return Err(format!(
                "{name}[{axis}] must be finite and within ±{MAX_LOCAL_COORD}, got {val}"
            ));
        }
    }
    Ok(())
}

/// Validate a normalized vehicle identifier (`1..=48` ASCII lowercase/digits/`_`/`-`, starting
/// with an ASCII alphanumeric character).
pub fn validate_vehicle_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > MAX_VEHICLE_NAME_LEN {
        return Err(format!(
            "name '{name}' must be 1..={MAX_VEHICLE_NAME_LEN} characters"
        ));
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return Err(format!(
            "name '{name}' must start with a lowercase ASCII letter or digit"
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
    {
        return Err(format!(
            "name '{name}' must contain only lowercase ASCII letters, digits, '_' or '-'"
        ));
    }
    Ok(())
}

/// Validate a sanitized relative `/`-separated VFS path inside a vehicle definition.
pub fn validate_vfs_path(field: &str, path: &str) -> Result<(), String> {
    if path.is_empty() || path.len() > MAX_VEHICLE_VFS_PATH_LEN {
        return Err(format!(
            "{field}: path '{path}' must be 1..={MAX_VEHICLE_VFS_PATH_LEN} bytes"
        ));
    }
    if !path.bytes().all(|b| b.is_ascii_graphic() || b == b' ') {
        return Err(format!("{field}: path '{path}' must be printable ASCII"));
    }
    if path.contains('\\') || path.starts_with('/') || path.ends_with('/') || path.contains(':') {
        return Err(format!(
            "{field}: path '{path}' must be a relative '/'-separated VFS path"
        ));
    }
    if path
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(format!(
            "{field}: path '{path}' must not contain empty, '.' or '..' segments"
        ));
    }
    Ok(())
}

fn has_any_ext_ci(path: &str, exts: &[&str]) -> bool {
    let lower = path.to_ascii_lowercase();
    exts.iter().any(|ext| lower.ends_with(ext))
}

fn validate_tag_name(field: &str, tag: &str) -> Result<(), String> {
    if tag.is_empty() || tag.len() > MAX_VEHICLE_TAG_LEN {
        return Err(format!(
            "{field}: '{tag}' must be 1..={MAX_VEHICLE_TAG_LEN} characters"
        ));
    }
    if !tag
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(format!(
            "{field}: '{tag}' must contain only ASCII letters, digits, '_', '-', or '.'"
        ));
    }
    Ok(())
}

fn validate_hull(hull: &VehicleHullDef) -> Result<(), String> {
    check_local_vec3("hull.mins", hull.mins)?;
    check_local_vec3("hull.maxs", hull.maxs)?;
    for axis in 0..3 {
        let extent = hull.maxs[axis] - hull.mins[axis];
        if !extent.is_finite() || !(MIN_HULL_EXTENT..=MAX_HULL_EXTENT).contains(&extent) {
            return Err(format!(
                "hull extent on axis {axis} ({extent}) must be in \
                 {MIN_HULL_EXTENT}..={MAX_HULL_EXTENT}"
            ));
        }
    }
    check_finite_range("hull.mass_kg", hull.mass_kg, MIN_MASS_KG, MAX_MASS_KG)?;
    let hull_height = hull.maxs[2] - hull.mins[2];
    check_finite_range(
        "hull.ground_clearance",
        hull.ground_clearance,
        0.0,
        (hull_height - 4.0).clamp(0.0, 128.0),
    )?;
    if let Some(deck) = hull.deck_height {
        check_finite_range("hull.deck_height", deck, hull.mins[2], hull.maxs[2])?;
    }
    check_finite_range(
        "hull.superstructure_half_length",
        hull.superstructure_half_length,
        0.0,
        MAX_HULL_EXTENT * 0.5,
    )?;
    if hull.collision_boxes.len() > MAX_HULL_COLLISION_BOXES {
        return Err(format!(
            "hull.collision_boxes count {} exceeds max {MAX_HULL_COLLISION_BOXES}",
            hull.collision_boxes.len()
        ));
    }
    for (i, bx) in hull.collision_boxes.iter().enumerate() {
        check_local_vec3(&format!("hull.collision_boxes[{i}].mins"), bx.mins)?;
        check_local_vec3(&format!("hull.collision_boxes[{i}].maxs"), bx.maxs)?;
        for axis in 0..3 {
            let ext = bx.maxs[axis] - bx.mins[axis];
            if !ext.is_finite() || ext <= 0.0 || ext > MAX_HULL_EXTENT {
                return Err(format!(
                    "hull.collision_boxes[{i}] axis {axis} extent ({ext}) must be in \
                     (0, {MAX_HULL_EXTENT}]"
                ));
            }
        }
    }
    Ok(())
}

fn validate_handling(h: &VehicleHandlingDef) -> Result<(), String> {
    check_finite_range(
        "handling.max_forward_speed",
        h.max_forward_speed,
        1.0,
        2000.0,
    )?;
    check_finite_range(
        "handling.max_reverse_speed",
        h.max_reverse_speed,
        0.0,
        1000.0,
    )?;
    check_finite_range("handling.acceleration", h.acceleration, 1.0, 4000.0)?;
    check_finite_range("handling.brake_decel", h.brake_decel, 1.0, 4000.0)?;
    check_finite_range("handling.rolling_drag", h.rolling_drag, 0.0, 20.0)?;
    check_finite_range("handling.lateral_grip", h.lateral_grip, 0.0, 40.0)?;
    check_finite_range(
        "handling.turn_rate_deg_per_sec",
        h.turn_rate_deg_per_sec,
        1.0,
        360.0,
    )?;
    check_finite_range(
        "handling.max_steer_angle_deg",
        h.max_steer_angle_deg,
        0.0,
        75.0,
    )?;
    check_finite_range("handling.wheel_radius", h.wheel_radius, 1.0, 128.0)?;
    check_finite_range("handling.step_height", h.step_height, 0.0, 64.0)?;
    check_finite_range("handling.max_climb_deg", h.max_climb_deg, 1.0, 75.0)?;
    Ok(())
}

fn validate_suspension(s: &VehicleSuspensionDef) -> Result<(), String> {
    if !(MIN_SUSPENSION_PROBES..=MAX_SUSPENSION_PROBES).contains(&s.probes.len()) {
        return Err(format!(
            "suspension.probes count {} must be in \
             {MIN_SUSPENSION_PROBES}..={MAX_SUSPENSION_PROBES}",
            s.probes.len()
        ));
    }
    for (i, &[x, y]) in s.probes.iter().enumerate() {
        check_finite_range(
            &format!("suspension.probes[{i}][0]"),
            x,
            -MAX_LOCAL_COORD,
            MAX_LOCAL_COORD,
        )?;
        check_finite_range(
            &format!("suspension.probes[{i}][1]"),
            y,
            -MAX_LOCAL_COORD,
            MAX_LOCAL_COORD,
        )?;
    }
    check_finite_range("suspension.sag", s.sag, 1.0, 64.0)?;
    check_finite_range("suspension.travel", s.travel, 0.0, 64.0)?;
    check_finite_range("suspension.droop", s.droop, 0.0, 64.0)?;
    check_finite_range("suspension.damping", s.damping, 0.0, 4.0)?;
    check_finite_range("suspension.tilt_rate", s.tilt_rate, 0.1, 60.0)?;
    check_finite_range("suspension.body_pitch_per_g", s.body_pitch_per_g, 0.0, 30.0)?;
    check_finite_range("suspension.body_roll_per_g", s.body_roll_per_g, 0.0, 30.0)?;
    Ok(())
}

fn validate_health(h: &VehicleHealthDef) -> Result<(), String> {
    if !(1..=MAX_VEHICLE_HEALTH).contains(&h.max_health) {
        return Err(format!(
            "health.max_health ({}) must be in 1..={MAX_VEHICLE_HEALTH}",
            h.max_health
        ));
    }
    if !(1_000..=600_000).contains(&h.default_respawn_ms) {
        return Err(format!(
            "health.default_respawn_ms ({}) must be in 1000..=600000",
            h.default_respawn_ms
        ));
    }
    let m = &h.damage_multipliers;
    for (field, val) in [
        ("bullet", m.bullet),
        ("explosive", m.explosive),
        ("anti_tank", m.anti_tank),
        ("satchel", m.satchel),
        ("landmine", m.landmine),
        ("airstrike", m.airstrike),
        ("artillery", m.artillery),
        ("flamethrower", m.flamethrower),
    ] {
        check_finite_range(
            &format!("health.damage_multipliers.{field}"),
            val,
            0.0,
            10.0,
        )?;
    }
    Ok(())
}

fn validate_buoyancy(b: &VehicleBuoyancyDef) -> Result<(), String> {
    check_finite_range("buoyancy.draft", b.draft, 1.0, 256.0)?;
    check_finite_range("buoyancy.water_max_speed", b.water_max_speed, 1.0, 2_000.0)?;
    check_finite_range("buoyancy.water_accel", b.water_accel, 1.0, 4_000.0)?;
    check_finite_range("buoyancy.water_turn_rate", b.water_turn_rate, 1.0, 360.0)?;
    check_finite_range("buoyancy.water_drag", b.water_drag, 0.05, 20.0)?;
    check_finite_range(
        "buoyancy.buoyancy_stiffness",
        b.buoyancy_stiffness,
        1.0,
        120.0,
    )?;
    Ok(())
}

fn validate_sound_override(field: &str, path: &str) -> Result<(), String> {
    validate_vfs_path(field, path)?;
    if !has_any_ext_ci(path, &[".wav", ".ogg"]) {
        return Err(format!("{field}: '{path}' must end in .wav or .ogg"));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_common_weapon_params(
    prefix: &str,
    fire_mode: VehicleWeaponFireMode,
    fire_interval_ms: Option<i32>,
    rpm: Option<f32>,
    projectile_speed: f32,
    gravity_scale: f32,
    splash_radius: f32,
    splash_damage: Option<i32>,
    burst_count: u8,
    burst_interval_ms: i32,
    clip_size: u16,
    spread_deg: f32,
    fire_sound: Option<&str>,
) -> Result<(), String> {
    if let Some(ms) = fire_interval_ms
        && !(20..=60_000).contains(&ms)
    {
        return Err(format!(
            "{prefix}.fire_interval_ms ({ms}) must be in 20..=60000"
        ));
    }
    if let Some(rate) = rpm {
        check_finite_range(&format!("{prefix}.rpm"), rate, 1.0, 3_000.0)?;
    }
    let min_speed = match fire_mode {
        VehicleWeaponFireMode::Projectile => 100.0,
        VehicleWeaponFireMode::Hitscan => 0.0,
    };
    check_finite_range(
        &format!("{prefix}.projectile_speed"),
        projectile_speed,
        min_speed,
        20_000.0,
    )?;
    check_finite_range(
        &format!("{prefix}.gravity_scale"),
        gravity_scale,
        0.0,
        MAX_WEAPON_GRAVITY_SCALE,
    )?;
    check_finite_range(
        &format!("{prefix}.splash_radius"),
        splash_radius,
        0.0,
        1024.0,
    )?;
    if let Some(sd) = splash_damage
        && !(0..=2_000).contains(&sd)
    {
        return Err(format!("{prefix}.splash_damage ({sd}) must be in 0..=2000"));
    }
    if !(1..=MAX_WEAPON_BURST_COUNT).contains(&burst_count) {
        return Err(format!(
            "{prefix}.burst_count ({burst_count}) must be in 1..={MAX_WEAPON_BURST_COUNT}"
        ));
    }
    if !(15..=5_000).contains(&burst_interval_ms) {
        let ms = burst_interval_ms;
        return Err(format!(
            "{prefix}.burst_interval_ms ({ms}) must be in 15..=5000"
        ));
    }
    if clip_size > MAX_WEAPON_CLIP_SIZE {
        return Err(format!(
            "{prefix}.clip_size ({clip_size}) must be in 0..={MAX_WEAPON_CLIP_SIZE}"
        ));
    }
    check_finite_range(
        &format!("{prefix}.spread_deg"),
        spread_deg,
        0.0,
        MAX_WEAPON_SPREAD_DEG,
    )?;
    if let Some(sound) = fire_sound {
        validate_sound_override(&format!("{prefix}.fire_sound"), sound)?;
    }
    Ok(())
}

fn validate_weapons(w: &VehicleWeaponsDef) -> Result<(), String> {
    if let Some(cannon) = &w.main_cannon {
        if let Some(wref) = &cannon.weapon_ref {
            validate_tag_name("weapons.main_cannon.weapon_ref", wref)?;
        }
        check_finite_range(
            "weapons.main_cannon.turret_slew_deg_per_sec",
            cannon.turret_slew_deg_per_sec,
            0.0,
            720.0,
        )?;
        check_local_vec3(
            "weapons.main_cannon.turret_pivot_local",
            cannon.turret_pivot_local,
        )?;
        check_local_vec3("weapons.main_cannon.muzzle_offset", cannon.muzzle_offset)?;
        if let Some(tag) = &cannon.muzzle_tag {
            validate_tag_name("weapons.main_cannon.muzzle_tag", tag)?;
        }
        if !(50..=60_000).contains(&cannon.reload_ms) {
            return Err(format!(
                "weapons.main_cannon.reload_ms ({}) must be in 50..=60000",
                cannon.reload_ms
            ));
        }
        if !(1..=2_000).contains(&cannon.damage) {
            return Err(format!(
                "weapons.main_cannon.damage ({}) must be in 1..=2000",
                cannon.damage
            ));
        }
        validate_common_weapon_params(
            "weapons.main_cannon",
            cannon.fire_mode,
            cannon.fire_interval_ms,
            cannon.rpm,
            cannon.projectile_speed,
            cannon.gravity_scale,
            cannon.splash_radius,
            cannon.splash_damage,
            cannon.burst_count,
            cannon.burst_interval_ms,
            cannon.clip_size,
            cannon.spread_deg,
            cannon.fire_sound.as_deref(),
        )?;
    }
    if let Some(mg) = &w.top_mg {
        if let Some(wref) = &mg.weapon_ref {
            validate_tag_name("weapons.top_mg.weapon_ref", wref)?;
        }
        check_local_vec3("weapons.top_mg.pivot_offset", mg.pivot_offset)?;
        if let Some(tag) = &mg.muzzle_tag {
            validate_tag_name("weapons.top_mg.muzzle_tag", tag)?;
        }
        if !(20..=10_000).contains(&mg.fire_interval_ms) {
            return Err(format!(
                "weapons.top_mg.fire_interval_ms ({}) must be in 20..=10000",
                mg.fire_interval_ms
            ));
        }
        if !(1..=500).contains(&mg.damage) {
            return Err(format!(
                "weapons.top_mg.damage ({}) must be in 1..=500",
                mg.damage
            ));
        }
        if mg.reload_ms != 0 && !(50..=60_000).contains(&mg.reload_ms) {
            return Err(format!(
                "weapons.top_mg.reload_ms ({}) must be 0 or in 50..=60000",
                mg.reload_ms
            ));
        }
        check_finite_range("weapons.top_mg.cool_per_sec", mg.cool_per_sec, 0.0, 1000.0)?;
        check_finite_range(
            "weapons.top_mg.slew_deg_per_sec",
            mg.slew_deg_per_sec,
            1.0,
            720.0,
        )?;
        validate_common_weapon_params(
            "weapons.top_mg",
            mg.fire_mode,
            None,
            mg.rpm,
            mg.projectile_speed,
            mg.gravity_scale,
            mg.splash_radius,
            mg.splash_damage,
            mg.burst_count,
            mg.burst_interval_ms,
            mg.clip_size,
            mg.spread_deg,
            mg.fire_sound.as_deref(),
        )?;
    }
    if w.custom.len() > MAX_CUSTOM_VEHICLE_WEAPONS {
        return Err(format!(
            "weapons.custom count {} exceeds max {MAX_CUSTOM_VEHICLE_WEAPONS}",
            w.custom.len()
        ));
    }
    let mut seen_slots = BTreeSet::new();
    for (idx, cw) in w.custom.iter().enumerate() {
        let prefix = format!("weapons.custom[{idx}]");
        validate_vehicle_name(&cw.slot).map_err(|e| format!("{prefix}.slot: {e}"))?;
        if matches!(cw.slot.as_str(), "main_cannon" | "top_mg") {
            return Err(format!(
                "{prefix}.slot '{}' is reserved for built-in [weapons.{}]",
                cw.slot, cw.slot
            ));
        }
        if !seen_slots.insert(cw.slot.as_str()) {
            return Err(format!(
                "{prefix}.slot '{}' duplicates an earlier custom weapon slot",
                cw.slot
            ));
        }
        if let Some(wref) = &cw.weapon_ref {
            validate_tag_name(&format!("{prefix}.weapon_ref"), wref)?;
        }
        check_local_vec3(&format!("{prefix}.pivot_offset"), cw.pivot_offset)?;
        check_local_vec3(&format!("{prefix}.muzzle_offset"), cw.muzzle_offset)?;
        if let Some(tag) = &cw.muzzle_tag {
            validate_tag_name(&format!("{prefix}.muzzle_tag"), tag)?;
        }
        check_finite_range(
            &format!("{prefix}.slew_deg_per_sec"),
            cw.slew_deg_per_sec,
            0.0,
            720.0,
        )?;
        if !(1..=2_000).contains(&cw.damage) {
            return Err(format!(
                "{prefix}.damage ({}) must be in 1..=2000",
                cw.damage
            ));
        }
        if !(50..=60_000).contains(&cw.reload_ms) {
            return Err(format!(
                "{prefix}.reload_ms ({}) must be in 50..=60000",
                cw.reload_ms
            ));
        }
        check_finite_range(
            &format!("{prefix}.cool_per_sec"),
            cw.cool_per_sec,
            0.0,
            1000.0,
        )?;
        validate_common_weapon_params(
            &prefix,
            cw.fire_mode,
            cw.fire_interval_ms,
            cw.rpm,
            cw.projectile_speed,
            cw.gravity_scale,
            cw.splash_radius,
            cw.splash_damage,
            cw.burst_count,
            cw.burst_interval_ms,
            cw.clip_size,
            cw.spread_deg,
            cw.fire_sound.as_deref(),
        )?;
    }
    Ok(())
}

fn validate_seats(seats: &[VehicleSeatDef], weapons: &VehicleWeaponsDef) -> Result<(), String> {
    if seats.is_empty() || seats.len() > MAX_VEHICLE_SEATS {
        return Err(format!(
            "seats count {} must be in 1..={MAX_VEHICLE_SEATS}",
            seats.len()
        ));
    }
    if !seats[0].role.is_driver() {
        return Err("seats[0] must have role 'driver' or 'driver_gunner'".to_owned());
    }
    for (idx, seat) in seats.iter().enumerate() {
        if idx > 0 && seat.role.is_driver() {
            return Err(format!(
                "seats[{idx}] cannot have a driver role (only seats[0] drives)"
            ));
        }
        if seat.label.trim().is_empty()
            || seat.label.len() > 48
            || !seat
                .label
                .bytes()
                .all(|b| b.is_ascii_graphic() || b == b' ')
        {
            return Err(format!(
                "seats[{idx}].label must be 1..=48 printable ASCII characters"
            ));
        }
        validate_tag_name(&format!("seats[{idx}].attach_tag"), &seat.attach_tag)?;
        check_local_vec3(&format!("seats[{idx}].local_offset"), seat.local_offset)?;
        check_local_vec3(&format!("seats[{idx}].eye_offset"), seat.eye_offset)?;
        check_local_vec3(
            &format!("seats[{idx}].exit_local_offset"),
            seat.exit_local_offset,
        )?;
        check_finite_range(
            &format!("seats[{idx}].pitch_min_deg"),
            seat.pitch_min_deg,
            -89.0,
            89.0,
        )?;
        check_finite_range(
            &format!("seats[{idx}].pitch_max_deg"),
            seat.pitch_max_deg,
            -89.0,
            89.0,
        )?;
        if seat.pitch_min_deg > seat.pitch_max_deg {
            return Err(format!(
                "seats[{idx}] pitch_min_deg ({}) > pitch_max_deg ({})",
                seat.pitch_min_deg, seat.pitch_max_deg
            ));
        }
        match (seat.yaw_min_deg, seat.yaw_max_deg) {
            (Some(lo), Some(hi)) => {
                check_finite_range(&format!("seats[{idx}].yaw_min_deg"), lo, -180.0, 180.0)?;
                check_finite_range(&format!("seats[{idx}].yaw_max_deg"), hi, -180.0, 180.0)?;
                if lo > hi {
                    return Err(format!(
                        "seats[{idx}] yaw_min_deg ({lo}) > yaw_max_deg ({hi})"
                    ));
                }
            }
            (None, None) => {}
            _ => {
                return Err(format!(
                    "seats[{idx}] yaw_min_deg and yaw_max_deg must both be set or both omitted"
                ));
            }
        }
        if let Some(slot) = &seat.weapon_slot {
            match slot.as_str() {
                "main_cannon" => {
                    if weapons.main_cannon.is_none() {
                        return Err(format!(
                            "seats[{idx}].weapon_slot references 'main_cannon', which is not \
                             defined under [weapons.main_cannon]"
                        ));
                    }
                }
                "top_mg" => {
                    if weapons.top_mg.is_none() {
                        return Err(format!(
                            "seats[{idx}].weapon_slot references 'top_mg', which is not defined \
                             under [weapons.top_mg]"
                        ));
                    }
                }
                other => {
                    if !weapons.custom.iter().any(|cw| cw.slot == other) {
                        return Err(format!(
                            "seats[{idx}].weapon_slot '{other}' is unknown (expected \
                             'main_cannon', 'top_mg', or a [[weapons.custom]] slot)"
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

fn validate_model_path(field: &str, path: &str) -> Result<(), String> {
    validate_vfs_path(field, path)?;
    if !has_any_ext_ci(path, &[".glb", ".md3"]) {
        return Err(format!("{field}: '{path}' must end in .glb or .md3"));
    }
    Ok(())
}

fn validate_render(r: &VehicleRenderDef) -> Result<(), String> {
    validate_model_path("render.model_lod0", &r.model_lod0)?;
    if let Some(rig) = r.stock_rig.as_deref()
        && r.stock_rig_type().is_none()
    {
        return Err(format!(
            "render.stock_rig '{rig}' must be \"churchill\" or \"opel_blitz\""
        ));
    }
    for (field, opt) in [
        ("render.model_lod1", &r.model_lod1),
        ("render.damaged_model", &r.damaged_model),
        ("render.stock_hull_allies", &r.stock_hull_allies),
        ("render.stock_hull_axis", &r.stock_hull_axis),
        ("render.stock_turret_allies", &r.stock_turret_allies),
        ("render.stock_turret_axis", &r.stock_turret_axis),
        ("render.stock_damaged_axis", &r.stock_damaged_axis),
    ] {
        if let Some(path) = opt {
            validate_model_path(field, path)?;
        }
    }
    for (field, opt) in [
        ("render.hull_node", &r.hull_node),
        ("render.turret_node", &r.turret_node),
        ("render.barrel_node", &r.barrel_node),
        ("render.top_mg_node", &r.top_mg_node),
    ] {
        if let Some(node) = opt {
            validate_tag_name(field, node)?;
        }
    }
    for (field, nodes) in [
        ("render.track_nodes", &r.track_nodes),
        ("render.wheel_nodes", &r.wheel_nodes),
        ("render.steerable_wheel_nodes", &r.steerable_wheel_nodes),
    ] {
        if nodes.len() > MAX_VEHICLE_NODE_NAMES {
            return Err(format!(
                "{field} count {} exceeds max {MAX_VEHICLE_NODE_NAMES}",
                nodes.len()
            ));
        }
        for (i, node) in nodes.iter().enumerate() {
            validate_tag_name(&format!("{field}[{i}]"), node)?;
        }
    }
    Ok(())
}

fn validate_audio(a: &VehicleAudioDef) -> Result<(), String> {
    for (field, opt) in [
        ("audio.idle_loop", &a.idle_loop),
        ("audio.move_loop", &a.move_loop),
        ("audio.rev_up", &a.rev_up),
        ("audio.rev_down", &a.rev_down),
        ("audio.track_or_tyre_loop", &a.track_or_tyre_loop),
        ("audio.turret_start", &a.turret_start),
        ("audio.turret_spin", &a.turret_spin),
        ("audio.turret_stop", &a.turret_stop),
        ("audio.weapon_fire", &a.weapon_fire),
        ("audio.main_weapon_fire", &a.main_weapon_fire),
        ("audio.mg_fire", &a.mg_fire),
        ("audio.mg_overheat", &a.mg_overheat),
        ("audio.destruction", &a.destruction),
        ("audio.suspension_thump", &a.suspension_thump),
        ("audio.horn", &a.horn),
    ] {
        if let Some(path) = opt {
            validate_sound_override(field, path)?;
        }
    }
    Ok(())
}

fn validate_effects(e: &VehicleEffectsDef) -> Result<(), String> {
    for (field, opt) in [
        ("effects.exhaust", &e.exhaust),
        ("effects.damaged_smoke", &e.damaged_smoke),
        ("effects.critical_fire", &e.critical_fire),
        ("effects.destruction", &e.destruction),
        ("effects.main_muzzle", &e.main_muzzle),
        ("effects.mg_muzzle", &e.mg_muzzle),
    ] {
        if let Some(path) = opt {
            validate_vfs_path(field, path)?;
            if !has_any_ext_ci(path, &[".etgfx"]) {
                return Err(format!("{field}: '{path}' must end in .etgfx"));
            }
        }
    }
    Ok(())
}

//! Mover handling during prediction: collider cache, mounted-weapon arcs and riding /
//! carrying on movers (`CG_AdjustPositionForMover`).

use super::*;

/// Mounted-weapon view limits refreshed before every command (`CG_PredictPlayerState` sets
/// them on `cg.pmext`; the server re-reads them in `ClientThink_real`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum MountedArcs {
    /// MG42 / AA gun (`ps.viewlocked_entNum`): `harc = origin2[0]`, `varc = origin2[1]`,
    /// `centerangles = AngleNormalize180(angles2)`.
    Gun {
        harc: f32,
        varc: f32,
        centerangles: Vec3,
    },
    /// Tank MG: the tank's yaw and pitch (`tank->lerpAngles`).
    Tank { yaw: f32, pitch: f32 },
}

impl MountedArcs {
    pub(super) fn apply(self, ext: &mut PmoveExt) {
        match self {
            Self::Gun {
                harc,
                varc,
                centerangles,
            } => {
                ext.harc = harc;
                ext.varc = varc;
                ext.centerangles = centerangles;
            }
            Self::Tank { yaw, pitch } => {
                ext.centerangles.y = yaw;
                ext.centerangles.x = pitch;
            }
        }
    }
}

impl PredictionState {
    /// Refresh the cached `SOLID_BMODEL` colliders evaluated at `time` when the snapshot,
    /// `local_client`, or map splines changed; returns `true` if any solid brush model exists.
    pub(super) fn update_mover_cache(
        &mut self,
        entities: &[EntityState],
        time: i32,
        local_client: i32,
    ) -> bool {
        let key = (
            time,
            local_client,
            entities.as_ptr() as usize,
            entities.len(),
            Arc::as_ptr(&self.splines) as usize,
        );
        if self.cached_movers_key != Some(key) {
            self.cached_movers.clear();
            self.cached_mover_mask.fill(0);
            self.cached_mover_has_extra = false;
            for m in entities {
                if m.solid == SOLID_BMODEL
                    && m.modelindex > 0
                    && m.number != local_client
                    && is_prediction_solid(m)
                {
                    // `EF_PATH_LINK` train cars sit behind their parents.
                    let (origin, angles_deg) =
                        entity_transform_at(m, time, entities, &self.splines);
                    self.cached_movers.push(DynamicEntityCollider::InlineModel {
                        entity_num: m.number,
                        model_idx: m.modelindex as usize,
                        origin,
                        angles_deg,
                    });
                    if let Ok(u) = usize::try_from(m.number)
                        && u < NATIVE_MAX_GENTITIES
                    {
                        self.cached_mover_mask[u >> 6] |= 1u64 << (u & 63);
                    } else {
                        self.cached_mover_has_extra = true;
                    }
                }
            }
            self.cached_movers_key = Some(key);
        }
        !self.cached_movers.is_empty()
    }

    /// The mounted weapon's view limits for `ps` (`BG_PlayerMounted`), if any.
    pub(super) fn mounted_arcs(
        &self,
        ps: &PlayerState,
        frame: &PredictionFrame<'_>,
        rendered_entities: &[InterpolatedEntity],
    ) -> Option<MountedArcs> {
        let flags = EntityFlags::from_bits_truncate(ps.e_flags as u32);
        let find = |num: i32| find_entity_by_num(frame.entities, num);
        if flags.intersects(EntityFlags::MG42_ACTIVE | EntityFlags::AAGUN_ACTIVE) {
            let gun = find(ps.viewlocked_ent_num)?;
            let a = gun.angles2;
            return Some(MountedArcs::Gun {
                harc: gun.origin2.x,
                varc: gun.origin2.y,
                centerangles: Vec3::new(
                    angle_normalize_180(a.x),
                    angle_normalize_180(a.y),
                    angle_normalize_180(a.z),
                ),
            });
        }
        if flags.contains(EntityFlags::MOUNTEDTANK) {
            let parent = self.local_tag_parent?;
            let angles = find_interpolated_by_num(rendered_entities, parent)
                .map(|e| e.angles)
                .or_else(|| {
                    find(parent).map(|tank| entity_angles_at(tank, frame.cg_time, &self.splines))
                })?;
            return Some(MountedArcs::Tank {
                yaw: angles.y,
                pitch: angles.x,
            });
        }
        None
    }
}

impl PredictionState {
    /// Active mover `(entity_num, apply_yaw)` carrying `pm_state`: the ground entity when standing
    /// on a mover, or the tank's root mover when `EF_MOUNTEDTANK` leaves `ground_entity_num` as
    /// `ENTITYNUM_NONE` (tank gunners aim in world yaw, so `apply_yaw` is `false`).
    fn active_rider_mover(
        &self,
        eflags: EntityFlags,
        ground_entity_num: i32,
    ) -> Option<(i32, bool)> {
        let mounted_tank = eflags.contains(EntityFlags::MOUNTEDTANK);
        if ground_entity_num > 0 && ground_entity_num < ENTITYNUM_MAX_NORMAL {
            Some((ground_entity_num, !mounted_tank))
        } else if mounted_tank {
            self.local_tag_mover
                .or(self.local_tag_parent)
                .filter(|&n| n > 0 && n < ENTITYNUM_MAX_NORMAL)
                .map(|n| (n, false))
        } else {
            None
        }
    }

    /// Mover `(origin, angles)` at `frame.physics_time` from `frame.entities` (where `pmove`
    /// collided and `authoritative_ps` originated).
    pub(super) fn mover_pose_at_physics_time(
        &self,
        mover_num: i32,
        frame: &PredictionFrame<'_>,
    ) -> Option<MoverPose> {
        if mover_num <= 0 || mover_num >= ENTITYNUM_MAX_NORMAL {
            return None;
        }
        let mover =
            find_entity_by_num(frame.entities, mover_num).filter(|e| e.e_type == ET_MOVER)?;
        Some(entity_transform_at(
            mover,
            frame.physics_time,
            frame.entities,
            &self.splines,
        ))
    }

    /// `(old_pose_at_physics_time, new_pose_at_render_time)` for `mover_num`.
    ///
    /// Prefers the frame's already-interpolated `rendered_entities` pose so riders stay locked to
    /// the rendered vehicle across spline node transitions, `TR_INTERPOLATE` movers, and sub-ms
    /// render frames; falls back to evaluating `frame.entities` at `frame.cg_time` when no
    /// rendered list was supplied.
    fn resolve_mover_poses(
        &self,
        mover_num: i32,
        frame: &PredictionFrame<'_>,
        rendered_entities: &[InterpolatedEntity],
    ) -> Option<(MoverPose, MoverPose)> {
        let old_pose = self.mover_pose_at_physics_time(mover_num, frame)?;
        let new_pose = find_interpolated_by_num(rendered_entities, mover_num)
            .filter(|e| e.e_type == ET_MOVER)
            .map(|e| (e.origin, e.angles))
            .unwrap_or_else(|| {
                let mover = find_entity_by_num(frame.entities, mover_num)
                    .expect("validated in mover_pose_at_physics_time");
                entity_transform_at(mover, frame.cg_time, frame.entities, &self.splines)
            });
        Some((old_pose, new_pose))
    }

    /// Carry `pm_state` along with its ground mover / mounted tank to the rendered pose and record
    /// the frame-to-frame mover step for sub-tick interpolation.
    pub(super) fn apply_mover_carry(
        &mut self,
        pm_state: &mut PmovePlayerState,
        frame: &PredictionFrame<'_>,
        rendered_entities: &[InterpolatedEntity],
    ) {
        let current_mover = self.carry_with_ground_mover(pm_state, frame, rendered_entities);
        self.frame_mover_step = match (self.last_mover_pose, current_mover) {
            (Some((prev_num, prev_orig, prev_ang)), Some((curr_num, curr_orig, curr_ang)))
                if prev_num == curr_num =>
            {
                Some(((prev_orig, prev_ang), (curr_orig, curr_ang)))
            }
            _ => None,
        };
        self.last_mover_pose = current_mover;
    }

    /// `CG_AdjustPositionForMover` from `cg.physicsTime` to the rendered mover pose for the
    /// predicted player's ground entity or mounted tank hull.
    fn carry_with_ground_mover(
        &self,
        pm_state: &mut PmovePlayerState,
        frame: &PredictionFrame<'_>,
        rendered_entities: &[InterpolatedEntity],
    ) -> Option<(i32, Vec3, Vec3)> {
        if frame.entities.is_empty() {
            return None;
        }
        let (mover_num, apply_yaw) =
            self.active_rider_mover(pm_state.eflags, pm_state.ground_entity_num)?;
        let (old_pose, new_pose) = self.resolve_mover_poses(mover_num, frame, rendered_entities)?;
        let (origin, delta_angles) = carry_point_with_mover(pm_state.origin, old_pose, new_pose);
        pm_state.origin = origin;
        if apply_yaw && delta_angles.y != 0.0 {
            pm_state.delta_angles.y += delta_angles.y;
            pm_state.view_angles.y += delta_angles.y;
        }
        Some((mover_num, new_pose.0, new_pose.1))
    }
}

fn find_entity_by_num(entities: &[EntityState], number: i32) -> Option<&EntityState> {
    match entities.binary_search_by_key(&number, |e| e.number) {
        Ok(idx) => Some(&entities[idx]),
        Err(_) => entities.iter().find(|e| e.number == number),
    }
}

fn find_interpolated_by_num(
    entities: &[InterpolatedEntity],
    number: i32,
) -> Option<&InterpolatedEntity> {
    match entities.binary_search_by_key(&number, |e| e.number) {
        Ok(idx) => Some(&entities[idx]),
        Err(_) => entities.iter().find(|e| e.number == number),
    }
}

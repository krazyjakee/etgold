use std::collections::HashSet;

use glam::Vec3;

use super::super::routes::{MAX_ROUTE_DEPTH, MAX_ROUTE_NODES};
use super::{
    BotClass, BotRoleMask, BotTeam, GmCommand, GmError, GmMaxUsersMode, GmRuntime, GmValue,
    GoalStance, GoalTeamMask, MAX_COMMANDS_PER_STEP, MAX_DEBUG_MESSAGES, MAX_THREADS,
    MAX_TRIGGER_REGIONS, MAX_TRIGGERS, NativeFn, RegisteredRegion, RegisteredTrigger, RoleQuota,
    normalize_match_text,
};

impl GmRuntime {
    fn push_cmd(cmds: &mut Vec<GmCommand>, cmd: GmCommand) {
        if cmds.len() < MAX_COMMANDS_PER_STEP {
            cmds.push(cmd);
        }
    }

    pub(super) fn call_native(
        &mut self,
        native: NativeFn,
        args: &[GmValue],
        now_ms: u64,
        cmds: &mut Vec<GmCommand>,
    ) -> Result<(GmValue, Option<u64>), GmError> {
        match native {
            NativeFn::OnTrigger => {
                if let (Some(pat), Some(cb)) = (args.first().and_then(GmValue::as_str), args.get(1))
                    && self.triggers.len() < MAX_TRIGGERS
                {
                    let norm = normalize_match_text(pat);
                    self.triggers.push(RegisteredTrigger {
                        raw_pattern: pat.to_owned(),
                        norm_pattern: norm,
                        callback: cb.clone(),
                    });
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::OnTriggerRegion => {
                if let (Some(GmValue::Aabb { mins, maxs }), Some(cb_arg)) =
                    (args.first(), args.get(1))
                    && self.regions.len() < MAX_TRIGGER_REGIONS
                {
                    let (on_enter, on_exit, trigger_on_entity, trigger_on_class) = match cb_arg {
                        GmValue::Func(_) => (Some(cb_arg.clone()), None, None, None),
                        GmValue::Table(tid) => {
                            let enter = match self.heap.get(*tid, "OnEnter") {
                                f @ GmValue::Func(_) => Some(f),
                                _ => None,
                            };
                            let exit = match self.heap.get(*tid, "OnExit") {
                                f @ GmValue::Func(_) => Some(f),
                                _ => None,
                            };
                            let ent = self
                                .heap
                                .get(*tid, "TriggerOnEntity")
                                .as_str()
                                .map(str::to_owned);
                            let cls = self
                                .heap
                                .get(*tid, "TriggerOnClass")
                                .as_i64()
                                .and_then(omnibot_id_to_class);
                            (enter, exit, ent, cls)
                        }
                        _ => (None, None, None, None),
                    };
                    let id = self.regions.len() as i64;
                    self.regions.push(RegisteredRegion {
                        mins: mins.min(*maxs),
                        maxs: mins.max(*maxs),
                        trigger_on_entity,
                        trigger_on_class,
                        on_enter,
                        on_exit,
                        inside_entities: HashSet::new(),
                    });
                    return Ok((GmValue::Int(id), None));
                }
                Ok((GmValue::Int(-1), None))
            }
            NativeFn::RegionTriggerCreate => Ok((GmValue::Int(0), None)),
            NativeFn::SetAvailableMapGoals => {
                // `SetAvailableMapGoals(team, available, pattern_or_table)`
                let team = args
                    .first()
                    .and_then(GmValue::as_i64)
                    .map_or(GoalTeamMask::Both, omnibot_team_mask);
                let available = args.get(1).is_some_and(GmValue::is_truthy);
                let patterns = self.collect_strings(args.get(2));
                for pattern in patterns {
                    Self::push_cmd(
                        cmds,
                        GmCommand::SetAvailableMapGoals {
                            team,
                            available,
                            pattern,
                        },
                    );
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::SetGoalPriority => {
                // `SetGoalPriority(pattern_or_table, priority, [team], [class])`
                let patterns = self.collect_strings(args.first());
                let priority = args
                    .get(1)
                    .and_then(GmValue::as_f64)
                    .map_or(0.5, |p| (p as f32).clamp(0.0, 2.0));
                let team = args
                    .get(2)
                    .and_then(GmValue::as_i64)
                    .map_or(GoalTeamMask::Both, omnibot_team_mask);
                let class = args
                    .get(3)
                    .and_then(GmValue::as_i64)
                    .and_then(omnibot_id_to_class);
                for pattern in patterns {
                    Self::push_cmd(
                        cmds,
                        GmCommand::SetGoalPriority {
                            pattern,
                            priority,
                            team,
                            class,
                        },
                    );
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::SetMapGoalProperties => {
                let patterns = self.collect_strings(args.first());
                if let Some(GmValue::Table(tid)) = args.get(1) {
                    let stance = self
                        .heap
                        .get(*tid, "Stance")
                        .as_str()
                        .and_then(GoalStance::parse);
                    let min_camp_ms = self
                        .heap
                        .get(*tid, "MinCampTime")
                        .as_f64()
                        .filter(|&v| v >= 0.0)
                        .map(|s| (s * 1_000.0) as u32);
                    let max_camp_ms = self
                        .heap
                        .get(*tid, "MaxCampTime")
                        .as_f64()
                        .filter(|&v| v >= 0.0)
                        .map(|s| (s * 1_000.0) as u32);
                    let radius = self
                        .heap
                        .get(*tid, "Radius")
                        .as_f64()
                        .filter(|&v| v > 0.0)
                        .map(|v| v as f32);
                    let role_priority_bonus = self
                        .heap
                        .get(*tid, "RolePriorityBonus")
                        .as_f64()
                        .map(|v| (v as f32).clamp(0.0, 1.5));
                    let mut aim_vectors = Vec::new();
                    if let GmValue::Table(aim_tid) = self.heap.get(*tid, "AimVectors")
                        && let Some(atbl) = self.heap.tables.get(aim_tid)
                    {
                        for v in atbl.entries.values() {
                            if let GmValue::Vec3(vec) = v
                                && vec.is_finite()
                            {
                                aim_vectors.push(*vec);
                            }
                        }
                    }
                    for pattern in patterns {
                        Self::push_cmd(
                            cmds,
                            GmCommand::SetGoalProperties {
                                pattern,
                                stance,
                                min_camp_ms,
                                max_camp_ms,
                                radius,
                                role_priority_bonus,
                                aim_vectors: aim_vectors.clone(),
                            },
                        );
                    }
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::SetGoalRole | NativeFn::UtilSetRoleForGoals => {
                let patterns = self.collect_strings(args.first());
                let roles = self.collect_role_mask(args.get(1));
                for pattern in patterns {
                    Self::push_cmd(cmds, GmCommand::SetGoalRole { pattern, roles });
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::ClearGoalRole | NativeFn::UtilClearRoleForGoals => {
                let patterns = self.collect_strings(args.first());
                let roles = self.collect_role_mask(args.get(1));
                for pattern in patterns {
                    Self::push_cmd(cmds, GmCommand::ClearGoalRole { pattern, roles });
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::SetGoalGroup | NativeFn::UtilSetGroup => {
                let patterns = self.collect_strings(args.first());
                if let Some(group) = args.get(1).and_then(GmValue::as_str) {
                    for pattern in patterns {
                        Self::push_cmd(
                            cmds,
                            GmCommand::SetGoalGroup {
                                pattern,
                                group: group.to_owned(),
                            },
                        );
                    }
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilEnableGroup | NativeFn::UtilDisableGroup => {
                let enabled = matches!(native, NativeFn::UtilEnableGroup);
                if let Some(group) = args.first().and_then(GmValue::as_str) {
                    let team = args
                        .get(1)
                        .and_then(GmValue::as_i64)
                        .map_or(GoalTeamMask::Both, omnibot_team_mask);
                    Self::push_cmd(
                        cmds,
                        GmCommand::SetGroupEnabled {
                            group: group.to_owned(),
                            team,
                            enabled,
                        },
                    );
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilEnableGoal | NativeFn::UtilDisableGoal => {
                let available = matches!(native, NativeFn::UtilEnableGoal);
                let patterns = self.collect_strings(args.first());
                for pattern in patterns {
                    Self::push_cmd(
                        cmds,
                        GmCommand::SetAvailableMapGoals {
                            team: GoalTeamMask::Both,
                            available,
                            pattern,
                        },
                    );
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilMapDebugPrint | NativeFn::Print => {
                let message = args
                    .first()
                    .map_or_else(String::new, GmValue::to_display_string);
                if self.debug_messages.len() < MAX_DEBUG_MESSAGES {
                    self.debug_messages.push(message.clone());
                }
                Self::push_cmd(cmds, GmCommand::MapDebugPrint { message });
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilChangeSpawn => {
                if let (Some(team_id), Some(spawn_id)) = (
                    args.first().and_then(GmValue::as_i64),
                    args.get(1).and_then(GmValue::as_i64),
                ) && let Some(team) = omnibot_id_to_team(team_id)
                    && (1..=16).contains(&spawn_id)
                {
                    Self::push_cmd(
                        cmds,
                        GmCommand::ChangeSpawn {
                            team,
                            spawn_index: spawn_id as u8,
                            role: None,
                        },
                    );
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilChangeSpawnForRole => {
                if let (Some(team_id), Some(role_val), Some(spawn_id)) = (
                    args.first().and_then(GmValue::as_i64),
                    args.get(1),
                    args.get(2).and_then(GmValue::as_i64),
                ) && let Some(team) = omnibot_id_to_team(team_id)
                    && (1..=16).contains(&spawn_id)
                {
                    let role = self.collect_role_mask(Some(role_val));
                    Self::push_cmd(
                        cmds,
                        GmCommand::ChangeSpawn {
                            team,
                            spawn_index: spawn_id as u8,
                            role: (!role.is_empty()).then_some(role),
                        },
                    );
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilAddUsePoint => {
                let patterns = self.collect_strings(args.first());
                let mut points = Vec::new();
                match args.get(1) {
                    Some(GmValue::Vec3(v)) if v.is_finite() => points.push(*v),
                    Some(GmValue::Table(tid)) => {
                        if let Some(tbl) = self.heap.tables.get(*tid) {
                            for v in tbl.entries.values() {
                                if let GmValue::Vec3(p) = v
                                    && p.is_finite()
                                {
                                    points.push(*p);
                                }
                            }
                        }
                    }
                    _ => {}
                }
                for pattern in patterns {
                    for &point in &points {
                        Self::push_cmd(
                            cmds,
                            GmCommand::AddUsePoint {
                                pattern: pattern.clone(),
                                point,
                            },
                        );
                    }
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilSetMaxUsers
            | NativeFn::UtilSetMaxUsersInProgress
            | NativeFn::UtilSetMaxUsersInUse => {
                let mode = match native {
                    NativeFn::UtilSetMaxUsersInProgress => GmMaxUsersMode::InProgress,
                    NativeFn::UtilSetMaxUsersInUse => GmMaxUsersMode::InUse,
                    _ => GmMaxUsersMode::Both,
                };
                if let Some(cnt) = args.first().and_then(GmValue::as_i64) {
                    let count = cnt.max(0) as usize;
                    for pattern in self.collect_strings(args.get(1)) {
                        Self::push_cmd(
                            cmds,
                            GmCommand::SetMaxUsers {
                                pattern,
                                count,
                                mode,
                            },
                        );
                    }
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilLimitToClass => {
                // `Util.LimitToClass(pattern, team, class1, class2, ...)`
                let patterns = self.collect_strings(args.first());
                let team = args
                    .get(1)
                    .and_then(GmValue::as_i64)
                    .map_or(GoalTeamMask::Both, omnibot_team_mask);
                let mut classes = Vec::new();
                for arg in args.iter().skip(2) {
                    if let Some(id) = arg.as_i64()
                        && let Some(c) = omnibot_id_to_class(id)
                    {
                        classes.push(c);
                    }
                }
                for pattern in patterns {
                    Self::push_cmd(
                        cmds,
                        GmCommand::LimitToClass {
                            pattern,
                            team,
                            classes: classes.clone(),
                        },
                    );
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilLimitToWeapon => {
                let patterns = self.collect_strings(args.first());
                let mut weapons = Vec::new();
                for arg in args.iter().skip(1) {
                    if let Some(w) = arg.as_i64() {
                        weapons.push(w as i32);
                    }
                }
                for pattern in patterns {
                    Self::push_cmd(
                        cmds,
                        GmCommand::LimitToWeapon {
                            pattern,
                            weapons: weapons.clone(),
                        },
                    );
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilLimitToTeam => {
                // `Util.LimitToTeam(team, pattern)`: enables for `team`, disables for opposite.
                if let Some(team_id) = args.first().and_then(GmValue::as_i64)
                    && let Some(team) = omnibot_id_to_team(team_id)
                {
                    let other = match team {
                        BotTeam::Axis => GoalTeamMask::AlliesOnly,
                        BotTeam::Allies => GoalTeamMask::AxisOnly,
                        BotTeam::Spectator => GoalTeamMask::Both,
                    };
                    for pattern in self.collect_strings(args.get(1)) {
                        Self::push_cmd(
                            cmds,
                            GmCommand::SetAvailableMapGoals {
                                team: GoalTeamMask::from_team(team),
                                available: true,
                                pattern: pattern.clone(),
                            },
                        );
                        Self::push_cmd(
                            cmds,
                            GmCommand::SetAvailableMapGoals {
                                team: other,
                                available: false,
                                pattern,
                            },
                        );
                    }
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilRoutes => {
                if let Some(GmValue::Table(tid)) = args.first() {
                    self.extract_routes_table(*tid, cmds);
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilSetGoalPosition | NativeFn::UtilSetGoalOffset => {
                let is_offset = matches!(native, NativeFn::UtilSetGoalOffset);
                let (pos_opt, pat_arg) = match args {
                    [GmValue::Vec3(v), pat, ..] => (Some(*v), Some(pat)),
                    [x, y, z, pat, ..] => (
                        Some(Vec3::new(
                            x.as_f64().unwrap_or(0.0) as f32,
                            y.as_f64().unwrap_or(0.0) as f32,
                            z.as_f64().unwrap_or(0.0) as f32,
                        )),
                        Some(pat),
                    ),
                    _ => (None, None),
                };
                if let Some(pos) = pos_opt
                    && pos.is_finite()
                {
                    for pattern in self.collect_strings(pat_arg) {
                        if is_offset {
                            Self::push_cmd(
                                cmds,
                                GmCommand::SetGoalOffset {
                                    pattern,
                                    offset: pos,
                                },
                            );
                        } else {
                            Self::push_cmd(cmds, GmCommand::SetGoalPosition { pattern, pos });
                        }
                    }
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::WeaponSetAvailability => {
                // `WeaponTable.SetWeaponAvailability(class, weapon, available)`
                let class = args
                    .first()
                    .and_then(GmValue::as_i64)
                    .and_then(omnibot_id_to_class);
                if let Some(wep) = args.get(1).and_then(GmValue::as_i64)
                    && (0..=255).contains(&wep)
                {
                    let available = args.get(2).is_some_and(GmValue::is_truthy);
                    Self::push_cmd(
                        cmds,
                        GmCommand::SetWeaponAvailability {
                            team: None,
                            class,
                            weapon_id: wep as u8,
                            available,
                        },
                    );
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::WeaponSetTeamAvailability => {
                // `WeaponTable.SetWeaponTeamAvailability(team, class, weapon, available)`
                let team = args
                    .first()
                    .and_then(GmValue::as_i64)
                    .and_then(omnibot_id_to_team);
                let class = args
                    .get(1)
                    .and_then(GmValue::as_i64)
                    .and_then(omnibot_id_to_class);
                if let Some(wep) = args.get(2).and_then(GmValue::as_i64)
                    && (0..=255).contains(&wep)
                {
                    let available = args.get(3).is_some_and(GmValue::is_truthy);
                    Self::push_cmd(
                        cmds,
                        GmCommand::SetWeaponAvailability {
                            team,
                            class,
                            weapon_id: wep as u8,
                            available,
                        },
                    );
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::WpSetWaypointFlag => {
                // `Wp.SetWaypointFlag(name, "closed", bool)`
                if let (Some(name), Some(flag)) = (
                    args.first().and_then(GmValue::as_str),
                    args.get(1).and_then(GmValue::as_str),
                ) {
                    let state = args.get(2).is_some_and(GmValue::is_truthy);
                    if flag.eq_ignore_ascii_case("closed") {
                        Self::push_cmd(
                            cmds,
                            GmCommand::SetNavGate {
                                name: name.to_owned(),
                                open: !state,
                            },
                        );
                    }
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::DynamicPathsUpdated => {
                Self::push_cmd(cmds, GmCommand::DynamicPathsUpdated);
                Ok((GmValue::Null, None))
            }
            NativeFn::Aabb => {
                if args.len() >= 6 {
                    let a = Vec3::new(
                        args[0].as_f64().unwrap_or(0.0) as f32,
                        args[1].as_f64().unwrap_or(0.0) as f32,
                        args[2].as_f64().unwrap_or(0.0) as f32,
                    );
                    let b = Vec3::new(
                        args[3].as_f64().unwrap_or(0.0) as f32,
                        args[4].as_f64().unwrap_or(0.0) as f32,
                        args[5].as_f64().unwrap_or(0.0) as f32,
                    );
                    if a.is_finite() && b.is_finite() {
                        return Ok((
                            GmValue::Aabb {
                                mins: a.min(b),
                                maxs: a.max(b),
                            },
                            None,
                        ));
                    }
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::Vec3Ctor => {
                let x = args.first().and_then(GmValue::as_f64).unwrap_or(0.0) as f32;
                let y = args.get(1).and_then(GmValue::as_f64).unwrap_or(0.0) as f32;
                let z = args.get(2).and_then(GmValue::as_f64).unwrap_or(0.0) as f32;
                let v = if x.is_finite() && y.is_finite() && z.is_finite() {
                    Vec3::new(x, y, z)
                } else {
                    Vec3::ZERO
                };
                Ok((GmValue::Vec3(v), None))
            }
            NativeFn::Sleep => {
                let secs = args
                    .first()
                    .and_then(GmValue::as_f64)
                    .unwrap_or(0.0)
                    .clamp(0.0, 3_600.0);
                let ms = (secs * 1_000.0).round() as u64;
                Ok((GmValue::Null, Some(ms.max(1))))
            }
            NativeFn::Yield => Ok((GmValue::Null, Some(1))),
            NativeFn::Thread => {
                if let Some(GmValue::Func(fid)) = args.first() {
                    if self.threads.len() >= MAX_THREADS {
                        return Err(GmError::ThreadLimitExceeded);
                    }
                    let map_this = self.globals.get("Map").cloned().unwrap_or(GmValue::Null);
                    let mut th = self.make_thread(*fid, map_this, &args[1..])?;
                    th.wake_ms = now_ms;
                    let tid = self.threads.len() as i64;
                    self.threads.push(th);
                    return Ok((GmValue::Int(tid), None));
                }
                Ok((GmValue::Int(-1), None))
            }
            NativeFn::TableCount => {
                let cnt = match args.first() {
                    Some(GmValue::Table(tid)) => {
                        self.heap.tables.get(*tid).map_or(0, |t| t.entries.len()) as i64
                    }
                    _ => 0,
                };
                Ok((GmValue::Int(cnt), None))
            }
            NativeFn::GetEntName => {
                let v = match args.first() {
                    Some(GmValue::Table(tid)) => self.heap.get(*tid, "_name"),
                    _ => GmValue::Str(String::new()),
                };
                Ok((v, None))
            }
            NativeFn::GetEntTeam => {
                let v = match args.first() {
                    Some(GmValue::Table(tid)) => self.heap.get(*tid, "_team"),
                    _ => GmValue::Int(0),
                };
                Ok((v, None))
            }
            NativeFn::GetEntClass => {
                let v = match args.first() {
                    Some(GmValue::Table(tid)) => self.heap.get(*tid, "_class"),
                    _ => GmValue::Int(0),
                };
                Ok((v, None))
            }
            NativeFn::GetEntPosition => {
                let v = match args.first() {
                    Some(GmValue::Table(tid)) => self.heap.get(*tid, "_pos"),
                    _ => GmValue::Vec3(Vec3::ZERO),
                };
                Ok((v, None))
            }
            NativeFn::EntityIsValid => Ok((
                GmValue::Bool(matches!(
                    args.first(),
                    Some(GmValue::Table(_) | GmValue::Int(_))
                )),
                None,
            )),
            NativeFn::UtilNoOp => Ok((GmValue::Null, None)),
        }
    }

    fn collect_strings(&self, val: Option<&GmValue>) -> Vec<String> {
        match val {
            Some(GmValue::Str(s)) => vec![s.clone()],
            Some(GmValue::Table(tid)) => self
                .heap
                .tables
                .get(*tid)
                .map(|t| {
                    t.entries
                        .values()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    fn collect_role_mask(&self, val: Option<&GmValue>) -> BotRoleMask {
        match val {
            Some(GmValue::Int(bits)) => BotRoleMask::from_bits(*bits as u32),
            Some(GmValue::Str(s)) => BotRoleMask::parse(s).unwrap_or(BotRoleMask::NONE),
            Some(GmValue::Table(tid)) => {
                let mut mask = BotRoleMask::NONE;
                if let Some(tbl) = self.heap.tables.get(*tid) {
                    for v in tbl.entries.values() {
                        if let Some(bits) = v.as_i64() {
                            mask.insert(BotRoleMask::from_bits(bits as u32));
                        } else if let Some(s) = v.as_str()
                            && let Some(r) = BotRoleMask::parse(s)
                        {
                            mask.insert(r);
                        }
                    }
                }
                mask
            }
            _ => BotRoleMask::NONE,
        }
    }

    pub(super) fn sync_min_class_counts(&mut self, cmds: &mut Vec<GmCommand>) {
        let teams = [(0usize, BotTeam::Axis), (1usize, BotTeam::Allies)];
        let classes = [
            (0usize, "1", BotClass::Soldier),
            (1usize, "2", BotClass::Medic),
            (2usize, "3", BotClass::Engineer),
            (3usize, "4", BotClass::FieldOps),
            (4usize, "5", BotClass::CovertOps),
        ];
        for (ti, team) in teams {
            let tid = self.server_min_class_tables[ti];
            for (ci, key, class) in classes {
                let val = self.heap.get(tid, key);
                if let Some(n) = val.as_i64() {
                    let count = n.max(0) as usize;
                    if self.last_min_class[ti][ci] != Some(count) {
                        self.last_min_class[ti][ci] = Some(count);
                        Self::push_cmd(
                            cmds,
                            GmCommand::SetMinClassCount {
                                team,
                                class,
                                min: count,
                            },
                        );
                    }
                }
            }
        }
    }

    pub(super) fn extract_routes_table(&self, root_tid: usize, cmds: &mut Vec<GmCommand>) {
        let Some(root) = self.heap.tables.get(root_tid) else {
            return;
        };
        let mut emitted = 0usize;
        for (goal_pat, goal_val) in &root.entries {
            if let GmValue::Table(goal_tid) = goal_val {
                self.walk_route_entries(goal_pat, None, *goal_tid, 0, &mut emitted, cmds);
            }
        }
    }

    fn walk_route_entries(
        &self,
        goal_pat: &str,
        parent_node: Option<&str>,
        tid: usize,
        depth: usize,
        emitted: &mut usize,
        cmds: &mut Vec<GmCommand>,
    ) {
        if depth >= MAX_ROUTE_DEPTH || *emitted >= MAX_ROUTE_NODES {
            return;
        }
        let Some(tbl) = self.heap.tables.get(tid) else {
            return;
        };
        for (key, val) in &tbl.entries {
            if key.eq_ignore_ascii_case("weight") {
                continue;
            }
            if *emitted >= MAX_ROUTE_NODES {
                break;
            }
            let weight = match val {
                GmValue::Table(sub_tid) => self
                    .heap
                    .get(*sub_tid, "Weight")
                    .as_f64()
                    .or_else(|| self.heap.get(*sub_tid, "weight").as_f64())
                    .map_or(1.0, |w| (w as f32).max(0.0)),
                GmValue::Int(n) => (*n as f32).max(0.0),
                GmValue::Float(f) => (*f as f32).max(0.0),
                _ => 1.0,
            };
            Self::push_cmd(
                cmds,
                GmCommand::RegisterRouteBranch {
                    goal_pattern: goal_pat.to_owned(),
                    parent_node: parent_node.map(str::to_owned),
                    target_node: key.clone(),
                    weight,
                },
            );
            *emitted += 1;
            if let GmValue::Table(sub_tid) = val {
                self.walk_route_entries(
                    goal_pat,
                    Some(key.as_str()),
                    *sub_tid,
                    depth + 1,
                    emitted,
                    cmds,
                );
            }
        }
    }

    pub(super) fn extract_roles_table(&self, roles_tid: usize, cmds: &mut Vec<GmCommand>) {
        let Some(root) = self.heap.tables.get(roles_tid) else {
            return;
        };
        for (team_key, team_val) in &root.entries {
            let team = match team_key.to_ascii_uppercase().as_str() {
                "AXIS" => BotTeam::Axis,
                "ALLIES" => BotTeam::Allies,
                _ => continue,
            };
            let GmValue::Table(team_tid) = team_val else {
                continue;
            };
            let Some(team_tbl) = self.heap.tables.get(*team_tid) else {
                continue;
            };
            let mut quotas = Vec::new();
            for (role_key, role_val) in &team_tbl.entries {
                let Some(role_mask) = BotRoleMask::parse(role_key) else {
                    continue;
                };
                if role_mask.is_empty() {
                    continue;
                }
                let GmValue::Table(rtid) = role_val else {
                    continue;
                };
                let numbots = self
                    .heap
                    .get(*rtid, "numbots")
                    .as_f64()
                    .map_or(1.0, |n| (n as f32).max(0.1));
                let mut quota = RoleQuota::new(role_mask, numbots);
                if let Some(min_b) = self.heap.get(*rtid, "minbots").as_i64() {
                    quota = quota.with_min_bots(min_b.max(0) as usize);
                }
                if let Some(cls_id) = self.heap.get(*rtid, "crucialClass").as_i64()
                    && let Some(cls) = omnibot_id_to_class(cls_id)
                {
                    quota = quota.with_preferred_class(cls);
                }
                if let Some(spawn_id) = self.heap.get(*rtid, "spawnpt").as_i64()
                    && (1..=16).contains(&spawn_id)
                {
                    Self::push_cmd(
                        cmds,
                        GmCommand::ChangeSpawn {
                            team,
                            spawn_index: spawn_id as u8,
                            role: Some(role_mask),
                        },
                    );
                }
                quotas.push(quota);
            }
            if !quotas.is_empty() {
                Self::push_cmd(cmds, GmCommand::SetRoleQuotas { team, quotas });
            }
        }
    }
}

fn omnibot_team_mask(team_id: i64) -> GoalTeamMask {
    match team_id {
        1 => GoalTeamMask::AxisOnly,
        2 => GoalTeamMask::AlliesOnly,
        _ => GoalTeamMask::Both,
    }
}

fn omnibot_id_to_team(team_id: i64) -> Option<BotTeam> {
    match team_id {
        1 => Some(BotTeam::Axis),
        2 => Some(BotTeam::Allies),
        _ => None,
    }
}

fn omnibot_id_to_class(class_id: i64) -> Option<BotClass> {
    match class_id {
        1 => Some(BotClass::Soldier),
        2 => Some(BotClass::Medic),
        3 => Some(BotClass::Engineer),
        4 => Some(BotClass::FieldOps),
        5 => Some(BotClass::CovertOps),
        _ => None,
    }
}

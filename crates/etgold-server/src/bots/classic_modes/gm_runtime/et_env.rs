use etgold_physics::bg_classes::{
    WP_AKIMBO_COLT, WP_AKIMBO_LUGER, WP_AKIMBO_SILENCEDCOLT, WP_AKIMBO_SILENCEDLUGER, WP_BAZOOKA,
    WP_CARBINE, WP_COLT, WP_FG42, WP_FG42_SCOPE, WP_FLAMETHROWER, WP_GARAND, WP_GARAND_SCOPE,
    WP_GPG40, WP_GRENADE_LAUNCHER, WP_GRENADE_PINEAPPLE, WP_K43, WP_K43_SCOPE, WP_KAR98, WP_KNIFE,
    WP_KNIFE_KABAR, WP_LANDMINE, WP_LUGER, WP_M7, WP_MEDIC_SYRINGE, WP_MOBILE_BROWNING,
    WP_MOBILE_MG42, WP_MORTAR, WP_MORTAR2, WP_MP34, WP_MP40, WP_PANZERFAUST, WP_PLIERS,
    WP_SILENCED_COLT, WP_SILENCER, WP_SMOKE_BOMB, WP_SMOKE_MARKER, WP_STEN, WP_THOMPSON,
};
use etgold_physics::weapon::{WP_AMMO, WP_BINOCULARS, WP_DYNAMITE, WP_MEDKIT, WP_SATCHEL};
use glam::Vec3;

use super::heap::{GmValue, NativeFn};
use super::{GmError, GmRuntime};
use crate::bots::classic_modes::roles::BotRoleMask;
use crate::bots::classic_modes::types::GoalTeamMask;
use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;

impl GmRuntime {
    pub(super) fn install_stdlib(&mut self) -> Result<(), GmError> {
        let team_t = self.heap.new_table()?;
        self.heap.set(team_t, "AXIS".to_owned(), GmValue::Int(1))?;
        self.heap
            .set(team_t, "ALLIES".to_owned(), GmValue::Int(2))?;
        self.globals
            .insert("TEAM".to_owned(), GmValue::Table(team_t));

        // Omni-Bot ET class IDs: 1=SOLDIER, 2=MEDIC, 3=ENGINEER, 4=FIELDOPS, 5=COVERTOPS.
        let class_t = self.heap.new_table()?;
        self.heap
            .set(class_t, "ANYPLAYER".to_owned(), GmValue::Int(0))?;
        self.heap
            .set(class_t, "SOLDIER".to_owned(), GmValue::Int(1))?;
        self.heap
            .set(class_t, "MEDIC".to_owned(), GmValue::Int(2))?;
        self.heap
            .set(class_t, "ENGINEER".to_owned(), GmValue::Int(3))?;
        self.heap
            .set(class_t, "FIELDOPS".to_owned(), GmValue::Int(4))?;
        self.heap
            .set(class_t, "COVERTOPS".to_owned(), GmValue::Int(5))?;
        self.globals
            .insert("CLASS".to_owned(), GmValue::Table(class_t));

        // Exact bit values matching BotRoleMask.
        let role_t = self.heap.new_table()?;
        let role_entries: [(&str, BotRoleMask); 17] = [
            ("NONE", BotRoleMask::NONE),
            ("ATTACKER", BotRoleMask::ATTACKER),
            ("ATTACKER1", BotRoleMask::ATTACKER1),
            ("ATTACKER2", BotRoleMask::ATTACKER2),
            ("ATTACKER3", BotRoleMask::ATTACKER3),
            ("DEFENDER", BotRoleMask::DEFENDER),
            ("DEFENDER1", BotRoleMask::DEFENDER1),
            ("DEFENDER2", BotRoleMask::DEFENDER2),
            ("DEFENDER3", BotRoleMask::DEFENDER3),
            ("INFILTRATOR", BotRoleMask::INFILTRATOR),
            ("ESCORT", BotRoleMask::ESCORT),
            ("ROAMER", BotRoleMask::ROAMER),
            ("AMBUSHER", BotRoleMask::AMBUSHER),
            ("SNIPER", BotRoleMask::SNIPER),
            ("OFFENSECAP", BotRoleMask::OFFENSECAP),
            ("DEFENSECAP", BotRoleMask::DEFENSECAP),
            ("ALL", BotRoleMask::ALL),
        ];
        for (name, mask) in role_entries {
            self.heap.set(
                role_t,
                name.to_owned(),
                GmValue::Int(i64::from(mask.bits())),
            )?;
        }
        self.globals
            .insert("ROLE".to_owned(), GmValue::Table(role_t));

        // Mapped to exact W:ET WP_* IDs.
        let wep_t = self.heap.new_table()?;
        let wep_entries: [(&str, i32); 43] = [
            ("KNIFE", WP_KNIFE),
            ("KNIFE_KABAR", WP_KNIFE_KABAR),
            ("LUGER", WP_LUGER),
            ("COLT", WP_COLT),
            ("MP40", WP_MP40),
            ("THOMPSON", WP_THOMPSON),
            ("AXIS_GRENADE", WP_GRENADE_LAUNCHER),
            ("ALLY_GRENADE", WP_GRENADE_PINEAPPLE),
            ("PANZERFAUST", WP_PANZERFAUST),
            ("BAZOOKA", WP_BAZOOKA),
            ("FLAMETHROWER", WP_FLAMETHROWER),
            ("STEN", WP_STEN),
            ("MP34", WP_MP34),
            ("SYRINGE", WP_MEDIC_SYRINGE),
            ("AMMO_PACK", WP_AMMO),
            ("MEDKIT", WP_MEDKIT),
            ("DYNAMITE", WP_DYNAMITE),
            ("BINOCULARS", WP_BINOCULARS),
            ("PLIERS", WP_PLIERS),
            ("SMOKE_MARKER", WP_SMOKE_MARKER),
            ("KAR98", WP_KAR98),
            ("CARBINE", WP_CARBINE),
            ("GARAND", WP_GARAND),
            ("LANDMINE", WP_LANDMINE),
            ("SATCHEL", WP_SATCHEL),
            ("SMOKE_GRENADE", WP_SMOKE_BOMB),
            ("MOBILE_MG42", WP_MOBILE_MG42),
            ("MOBILE_BROWNING", WP_MOBILE_BROWNING),
            ("K43", WP_K43),
            ("FG42", WP_FG42),
            ("MORTAR", WP_MORTAR),
            ("MORTAR2", WP_MORTAR2),
            ("GPG40", WP_GPG40),
            ("M7", WP_M7),
            ("SILENCER", WP_SILENCER),
            ("SILENCED_COLT", WP_SILENCED_COLT),
            ("AKIMBO_COLT", WP_AKIMBO_COLT),
            ("AKIMBO_LUGER", WP_AKIMBO_LUGER),
            ("AKIMBO_SILENCED_COLT", WP_AKIMBO_SILENCEDCOLT),
            ("AKIMBO_SILENCED_LUGER", WP_AKIMBO_SILENCEDLUGER),
            ("GARAND_SCOPE", WP_GARAND_SCOPE),
            ("K43_SCOPE", WP_K43_SCOPE),
            ("FG42_SCOPE", WP_FG42_SCOPE),
        ];
        for (name, id) in wep_entries {
            self.heap
                .set(wep_t, name.to_owned(), GmValue::Int(i64::from(id)))?;
        }
        self.globals
            .insert("WEAPON".to_owned(), GmValue::Table(wep_t));

        let util_t = self.heap.new_table()?;
        let util_fns: [(&str, NativeFn); 25] = [
            ("MapDebugPrint", NativeFn::UtilMapDebugPrint),
            ("ChangeSpawn", NativeFn::UtilChangeSpawn),
            ("ChangeSpawnForRole", NativeFn::UtilChangeSpawnForRole),
            ("AddUsePoint", NativeFn::UtilAddUsePoint),
            ("SetMaxUsers", NativeFn::UtilSetMaxUsers),
            ("SetMaxUsersInProgress", NativeFn::UtilSetMaxUsersInProgress),
            ("SetMaxUsersInUse", NativeFn::UtilSetMaxUsersInUse),
            ("LimitToClass", NativeFn::UtilLimitToClass),
            ("LimitToWeapon", NativeFn::UtilLimitToWeapon),
            ("LimitToTeam", NativeFn::UtilLimitToTeam),
            ("EnableGroup", NativeFn::UtilEnableGroup),
            ("DisableGroup", NativeFn::UtilDisableGroup),
            ("SetGroup", NativeFn::UtilSetGroup),
            ("EnableGoal", NativeFn::UtilEnableGoal),
            ("DisableGoal", NativeFn::UtilDisableGoal),
            ("Routes", NativeFn::UtilRoutes),
            ("SetGoalPosition", NativeFn::UtilSetGoalPosition),
            ("SetGoalOffset", NativeFn::UtilSetGoalOffset),
            ("ClearRoleForGoals", NativeFn::UtilClearRoleForGoals),
            ("SetRoleForGoals", NativeFn::UtilSetRoleForGoals),
            ("SetRoleForTable", NativeFn::UtilSetRoleForGoals),
            ("RandomSpawn", NativeFn::UtilChangeSpawn),
            ("ForceRouting", NativeFn::UtilNoOp),
            ("UpdateSwitchData", NativeFn::UtilNoOp),
            ("BotChat", NativeFn::UtilNoOp),
        ];
        for (name, f) in util_fns {
            self.heap.set(util_t, name.to_owned(), GmValue::Native(f))?;
        }
        self.globals
            .insert("Util".to_owned(), GmValue::Table(util_t));

        let wt_t = self.heap.new_table()?;
        self.heap.set(
            wt_t,
            "SetWeaponAvailability".to_owned(),
            GmValue::Native(NativeFn::WeaponSetAvailability),
        )?;
        self.heap.set(
            wt_t,
            "SetWeaponTeamAvailability".to_owned(),
            GmValue::Native(NativeFn::WeaponSetTeamAvailability),
        )?;
        self.globals
            .insert("WeaponTable".to_owned(), GmValue::Table(wt_t));

        // `Server.MinClassCount[TEAM.AXIS][CLASS.*]`
        let server_t = self.heap.new_table()?;
        let mcc_t = self.heap.new_table()?;
        let axis_mcc = self.heap.new_table()?;
        let allies_mcc = self.heap.new_table()?;
        self.heap
            .set(mcc_t, "1".to_owned(), GmValue::Table(axis_mcc))?;
        self.heap
            .set(mcc_t, "2".to_owned(), GmValue::Table(allies_mcc))?;
        self.heap
            .set(server_t, "MinClassCount".to_owned(), GmValue::Table(mcc_t))?;
        self.server_min_class_tables = [axis_mcc, allies_mcc];
        self.globals
            .insert("Server".to_owned(), GmValue::Table(server_t));

        let wp_t = self.heap.new_table()?;
        self.heap.set(
            wp_t,
            "SetWaypointFlag".to_owned(),
            GmValue::Native(NativeFn::WpSetWaypointFlag),
        )?;
        self.globals.insert("Wp".to_owned(), GmValue::Table(wp_t));

        let rt_t = self.heap.new_table()?;
        self.heap.set(
            rt_t,
            "Create".to_owned(),
            GmValue::Native(NativeFn::RegionTriggerCreate),
        )?;
        self.globals
            .insert("RegionTrigger".to_owned(), GmValue::Table(rt_t));

        let trig_t = self.heap.new_table()?;
        self.heap
            .set(trig_t, "OnEnter".to_owned(), GmValue::Int(1))?;
        self.heap
            .set(trig_t, "OnExit".to_owned(), GmValue::Int(2))?;
        self.globals
            .insert("Trigger".to_owned(), GmValue::Table(trig_t));

        let global_fns: [(&str, NativeFn); 23] = [
            ("OnTrigger", NativeFn::OnTrigger),
            ("OnTriggerRegion", NativeFn::OnTriggerRegion),
            ("SetAvailableMapGoals", NativeFn::SetAvailableMapGoals),
            ("SetGoalPriority", NativeFn::SetGoalPriority),
            ("SetMapGoalProperties", NativeFn::SetMapGoalProperties),
            ("SetGoalRole", NativeFn::SetGoalRole),
            ("ClearGoalRole", NativeFn::ClearGoalRole),
            ("SetGoalGroup", NativeFn::SetGoalGroup),
            ("DynamicPathsUpdated", NativeFn::DynamicPathsUpdated),
            ("AABB", NativeFn::Aabb),
            ("Vec3", NativeFn::Vec3Ctor),
            ("Vector3", NativeFn::Vec3Ctor),
            ("sleep", NativeFn::Sleep),
            ("yield", NativeFn::Yield),
            ("thread", NativeFn::Thread),
            ("print", NativeFn::Print),
            ("echo", NativeFn::Print),
            ("tableCount", NativeFn::TableCount),
            ("GetEntName", NativeFn::GetEntName),
            ("GetEntTeam", NativeFn::GetEntTeam),
            ("GetEntClass", NativeFn::GetEntClass),
            ("GetEntPosition", NativeFn::GetEntPosition),
            ("EntityIsValid", NativeFn::EntityIsValid),
        ];
        for (name, f) in global_fns {
            self.globals.insert(name.to_owned(), GmValue::Native(f));
        }
        self.globals
            .insert("Map".to_owned(), GmValue::Table(self.heap.new_table()?));

        Ok(())
    }
}

pub(super) fn point_in_aabb(pos: Vec3, mins: Vec3, maxs: Vec3) -> bool {
    (mins.x..=maxs.x).contains(&pos.x)
        && (mins.y..=maxs.y).contains(&pos.y)
        && (mins.z..=maxs.z).contains(&pos.z)
}

pub(super) fn omnibot_team_mask(team_id: i64) -> GoalTeamMask {
    match team_id {
        1 => GoalTeamMask::AxisOnly,
        2 => GoalTeamMask::AlliesOnly,
        _ => GoalTeamMask::Both,
    }
}

pub(super) fn omnibot_id_to_team(team_id: i64) -> Option<BotTeam> {
    match team_id {
        1 => Some(BotTeam::Axis),
        2 => Some(BotTeam::Allies),
        _ => None,
    }
}

pub(super) const fn team_to_omnibot_id(team: BotTeam) -> i64 {
    match team {
        BotTeam::Axis => 1,
        BotTeam::Allies => 2,
        BotTeam::Spectator => 0,
    }
}

pub(super) fn omnibot_id_to_class(class_id: i64) -> Option<BotClass> {
    match class_id {
        1 => Some(BotClass::Soldier),
        2 => Some(BotClass::Medic),
        3 => Some(BotClass::Engineer),
        4 => Some(BotClass::FieldOps),
        5 => Some(BotClass::CovertOps),
        _ => None,
    }
}

pub(super) const fn class_to_omnibot_id(class: BotClass) -> i64 {
    match class {
        BotClass::Soldier => 1,
        BotClass::Medic => 2,
        BotClass::Engineer => 3,
        BotClass::FieldOps => 4,
        BotClass::CovertOps => 5,
    }
}

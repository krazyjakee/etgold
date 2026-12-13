//! Bank cycling (`weapnext` / `weapprev` / `weapnextinbank` / `weapprevinbank`),
//! `weaplastused`, and `weaponbank <n>` selection handlers (`CG_*Weapon_f`).

use super::super::*;
use super::{WeaponSelectContext, WeaponSelection};

impl WeaponSelection {
    /// `CG_NextWeap`.
    fn next_weap(
        &mut self,
        ctx: &WeaponSelectContext<'_>,
        switch_banks: bool,
        console: &mut Vec<String>,
    ) {
        let game = self.game_profile;
        let curweap = self.weapon_select;
        let mut num = curweap;
        let ce = etgold_physics::weapon_entry_for(game, curweap);
        if ce.kind & (WEAPON_TYPE_PISTOL | WEAPON_TYPE_RIFLE) != 0
            && ce.attributes & ATTRIBUT_AKIMBO == 0
        {
            num = ce.weap_alts;
        }
        let (bank, cycle) = weapon_bank_index_for(game, curweap).unwrap_or((0, 0));
        let mut nextbank = false;

        if self.config.cycle_all_weaps || !switch_banks {
            let mut newcycle = 0usize;
            let bank_steps = bank_len_for(game, bank).max(MAX_WEAPS_IN_BANK_MP);
            for _ in 0..bank_steps {
                num = next_weap_in_bank_bynum_for(game, num);
                if let Some((_, c)) = weapon_bank_index_for(game, num) {
                    newcycle = c;
                }
                if switch_banks {
                    if newcycle <= cycle {
                        nextbank = true;
                        break;
                    }
                } else if num == curweap {
                    return;
                }
                if Self::selectable(ctx, num) {
                    break;
                }
                if is_rifle_for(game, num) && Self::selectable(ctx, alt_of_for(game, num)) {
                    num = alt_of_for(game, num);
                    break;
                }
            }
        } else {
            nextbank = true;
        }

        if nextbank {
            let (mut newbank, mut newcycle) = (0usize, 0usize);
            for i in 0..MAX_WEAP_BANKS_MP {
                let b = (bank + i) as i32;
                num = if self.config.cycle_all_weaps {
                    next_bank_weap_for(game, b, cycle, false)
                } else {
                    match self.last_weap_sel_in_bank.get(bank + i + 1).copied() {
                        Some(w) if w != 0 => w,
                        _ => next_bank_weap_for(game, b, cycle, true),
                    }
                };
                if num == 0 {
                    continue;
                }
                if Self::selectable(ctx, num) {
                    break;
                }
                if is_rifle_for(game, num) && Self::selectable(ctx, alt_of_for(game, num)) {
                    num = alt_of_for(game, num);
                    break;
                }
                if let Some((nb, nc)) = weapon_bank_index_for(game, num) {
                    (newbank, newcycle) = (nb, nc);
                }
                num = 0;
                let len = bank_len_for(game, newbank);
                for step in 0..len.saturating_sub(1) {
                    let candidate = next_weap_in_bank_for(game, newbank, (newcycle + step) as i32);
                    if Self::selectable(ctx, candidate) {
                        num = candidate;
                        break;
                    }
                    if is_rifle_for(game, candidate)
                        && Self::selectable(ctx, alt_of_for(game, candidate))
                    {
                        num = alt_of_for(game, candidate);
                        break;
                    }
                }
                if num != 0 {
                    break;
                }
            }
        }

        self.finish_weapon_change(ctx, curweap, num, console);
    }

    /// `CG_PrevWeap`.
    fn prev_weap(
        &mut self,
        ctx: &WeaponSelectContext<'_>,
        switch_banks: bool,
        console: &mut Vec<String>,
    ) {
        let game = self.game_profile;
        let curweap = self.weapon_select;
        let mut num = curweap;
        let ce = etgold_physics::weapon_entry_for(game, curweap);
        if (ce.kind & WEAPON_TYPE_PISTOL != 0
            && ce.attributes & ATTRIBUT_SILENCED != 0
            && ce.attributes & ATTRIBUT_AKIMBO == 0)
            || ce.kind & WEAPON_TYPE_RIFLENADE != 0
        {
            num = ce.weap_alts;
        }
        let (bank, cycle) = weapon_bank_index_for(game, curweap).unwrap_or((0, 0));
        let mut prevbank = false;

        if self.config.cycle_all_weaps || !switch_banks {
            let mut newcycle = 0usize;
            let bank_steps = bank_len_for(game, bank).max(MAX_WEAPS_IN_BANK_MP);
            for _ in 0..=bank_steps {
                num = prev_weap_in_bank_bynum_for(game, num);
                if let Some((_, c)) = weapon_bank_index_for(game, num) {
                    newcycle = c;
                }
                if switch_banks {
                    if newcycle as i32 > cycle as i32 - 1 {
                        prevbank = true;
                        break;
                    }
                } else if num == curweap {
                    return;
                }
                if Self::selectable(ctx, num) {
                    break;
                }
                if is_rifle_for(game, num) && Self::selectable(ctx, alt_of_for(game, num)) {
                    num = alt_of_for(game, num);
                    break;
                }
            }
        } else {
            prevbank = true;
        }

        if prevbank {
            let mut newbank = 0usize;
            for i in 0..MAX_WEAP_BANKS_MP {
                num = prev_bank_weap_for(
                    game,
                    bank as i32 - i as i32,
                    cycle,
                    !self.config.cycle_all_weaps,
                );
                if num == 0 {
                    continue;
                }
                if Self::selectable(ctx, num) {
                    break;
                }
                if is_rifle_for(game, num) && Self::selectable(ctx, alt_of_for(game, num)) {
                    num = alt_of_for(game, num);
                    break;
                }
                if let Some((nb, _)) = weapon_bank_index_for(game, num) {
                    newbank = nb;
                }
                let bank_steps = bank_len_for(game, newbank).max(MAX_WEAPS_IN_BANK_MP) as i32;
                for j in (1..=bank_steps).rev() {
                    num = prev_weap_in_bank_for(game, newbank, j);
                    if Self::selectable(ctx, num) {
                        break;
                    }
                    if is_rifle_for(game, num) && Self::selectable(ctx, alt_of_for(game, num)) {
                        num = alt_of_for(game, num);
                        break;
                    }
                    num = 0;
                }
                if num != 0 {
                    break;
                }
            }
        }

        self.finish_weapon_change(ctx, curweap, num, console);
    }

    /// `weapnext` (`CG_NextWeapon_f`, after the zoom overload).
    pub fn next_weapon(&mut self, ctx: &WeaponSelectContext<'_>, console: &mut Vec<String>) {
        let follow =
            PmFlags::from_bits_truncate(ctx.snap_ps.pm_flags as u32).contains(PmFlags::FOLLOW);
        if follow || !self.can_switch(ctx) {
            return;
        }
        self.next_weap(ctx, true, console);
    }

    /// `weapprev` (`CG_PrevWeapon_f`, after the zoom overload).
    pub fn prev_weapon(&mut self, ctx: &WeaponSelectContext<'_>, console: &mut Vec<String>) {
        let follow =
            PmFlags::from_bits_truncate(ctx.snap_ps.pm_flags as u32).contains(PmFlags::FOLLOW);
        if follow || !self.can_switch(ctx) {
            return;
        }
        self.prev_weap(ctx, true, console);
    }

    /// `weapnextinbank` (`CG_NextWeaponInBank_f`).
    pub fn next_weapon_in_bank(
        &mut self,
        ctx: &WeaponSelectContext<'_>,
        console: &mut Vec<String>,
    ) {
        if self.can_switch(ctx) {
            self.next_weap(ctx, false, console);
        }
    }

    /// `weapprevinbank` (`CG_PrevWeaponInBank_f`).
    pub fn prev_weapon_in_bank(
        &mut self,
        ctx: &WeaponSelectContext<'_>,
        console: &mut Vec<String>,
    ) {
        if self.can_switch(ctx) {
            self.prev_weap(ctx, false, console);
        }
    }

    /// `weaplastused` (`CG_LastWeaponUsed_f`).
    pub fn last_weapon_used(&mut self, ctx: &WeaponSelectContext<'_>, console: &mut Vec<String>) {
        if !self.can_switch(ctx) {
            return;
        }
        if self.switchback_weapon == 0 {
            self.switchback_weapon = self.weapon_select;
            return;
        }
        if Self::selectable(ctx, self.switchback_weapon) {
            self.finish_weapon_change(ctx, self.weapon_select, self.switchback_weapon, console);
        } else {
            self.switchback_weapon = 0;
        }
    }

    /// `weaponbank <n>` (`CG_WeaponBank_f`).
    pub fn weapon_bank(
        &mut self,
        ctx: &WeaponSelectContext<'_>,
        bank: i32,
        console: &mut Vec<String>,
    ) {
        let _ = self.weapon_bank_with_feedback(ctx, bank, console);
    }

    /// `weaponbank <n>` (`CG_WeaponBank_f`), returning the failed weapon if the explicit bank
    /// request could not switch because ammo was unavailable while `cg_weapSwitchNoAmmoSounds` is
    /// enabled.
    pub fn weapon_bank_with_feedback(
        &mut self,
        ctx: &WeaponSelectContext<'_>,
        bank: i32,
        console: &mut Vec<String>,
    ) -> Option<WeaponId> {
        if !self.can_switch(ctx) || !(1..MAX_WEAP_BANKS_MP as i32).contains(&bank) {
            return None;
        }
        let game = self.game_profile;
        let snap = ctx.snap_ps;
        let ws = self.weapon_select;
        let (curbank, curcycle) = weapon_bank_index_for(game, ws).unwrap_or((0, 0));
        let bank = bank as usize;

        if bank == curbank {
            let anim = snap.weap_anim & !ANIM_TOGGLEBIT;
            if snap.weapon != ws
                || (snap.next_weapon != 0 && snap.weapon != snap.next_weapon)
                || anim == WEAP_ALTSWITCHFROM
                || anim == WEAP_ALTSWITCHTO
            {
                return None;
            }
        }

        // Disambiguate weapon bank collisions by unrolling the possibilities.
        let owns = |w: WeaponId| owns_weapon(snap.weapons, w.as_i32());
        if !self.config.weap_bank_collisions
            && (bank == 2 || bank == 3)
            && (owns(WeaponId::Mp40) || owns(WeaponId::Thompson))
        {
            use WeaponId as W;
            if owns(W::Mp40) && owns(W::Thompson) {
                let axis = i32::from(snap.persistant[PERS_TEAM]) == Team::Axis as i32;
                let own_smg = if axis { W::Mp40 } else { W::Thompson };
                let other_smg = if axis { W::Thompson } else { W::Mp40 };
                let pick = if bank == 2 { own_smg } else { other_smg };
                self.finish_weapon_change(ctx, ws, pick.as_i32(), console);
                return None;
            }
            let heavy = [
                W::MobileMg42,
                W::MobileBrowning,
                W::Flamethrower,
                W::Panzerfaust,
                W::Bazooka,
                W::Mortar2,
                W::Mortar,
            ];
            if heavy.iter().any(|w| owns(*w)) {
                let order: &[WeaponId] = if bank == 2 {
                    &[W::Mp40, W::Thompson]
                } else {
                    &heavy
                };
                if let Some(w) = order.iter().find(|w| Self::selectable(ctx, w.as_i32())) {
                    self.finish_weapon_change(ctx, ws, w.as_i32(), console);
                    return None;
                }
            }
        }

        let len = bank_len_for(game, bank);
        if len == 0 {
            return None;
        }
        // Pressing the active bank again starts at the slot immediately after the current weapon;
        // entering a different bank tries its last-used weapon first (or slot 0 if none), visiting
        // every populated slot once and wrapping cleanly.
        let cycle: i32 = if bank == curbank {
            curcycle as i32
        } else {
            let last = self.last_weap_sel_in_bank[bank];
            match (last != 0)
                .then(|| weapon_bank_index_for(game, last))
                .flatten()
            {
                Some((b, c)) if b == bank => c as i32 - 1,
                _ => -1,
            }
        };

        let mut found = None;
        let mut failed_no_ammo = None;
        for i in 0..len as i32 {
            let mut new_weapon = next_weap_in_bank_for(game, bank, cycle + i);
            if !self.config.weapalt_switches && bank == curbank {
                let cur_alt = alt_of_for(game, ws);
                let new_alt = alt_of_for(game, new_weapon);
                if (cur_alt != 0 && new_weapon == cur_alt) || (new_alt != 0 && new_alt == ws) {
                    continue;
                }
            }
            match self.check_selectable(ctx, new_weapon, true) {
                (true, _) => {
                    found = Some(new_weapon);
                    break;
                }
                (false, no_ammo) => {
                    failed_no_ammo = failed_no_ammo.or(no_ammo);
                }
            }
            if is_rifle_for(game, new_weapon) && self.config.weapalt_switches {
                let alt = alt_of_for(game, new_weapon);
                match self.check_selectable(ctx, alt, true) {
                    (true, _) => {
                        new_weapon = alt;
                        found = Some(new_weapon);
                        break;
                    }
                    (false, no_ammo) => {
                        failed_no_ammo = failed_no_ammo.or(no_ammo);
                    }
                }
            }
        }
        if let Some(new_weapon) = found {
            self.finish_weapon_change(ctx, ws, new_weapon, console);
            if new_weapon == ws {
                failed_no_ammo
            } else {
                None
            }
        } else {
            failed_no_ammo
        }
    }
}

//! Health and ammo supply cabinet (`misc_cabinet_health` / `misc_cabinet_supply`) pool,
//! regeneration, cut-off check, and `ET_CABINET_H` / `ET_CABINET_A` entity emission.

use etgold_net::EntityState;
use glam::Vec3;

use super::types::{
    AMMO_REGEN_MS, CABINET_MAXS, CABINET_MINS, Cabinet, ET_CABINET_A, ET_CABINET_H,
    HEALTH_REGEN_MS, NATIVE_CABINET_STATIC_STAND_DENSITY,
};
use super::{MapObjectives, encode_box_solid};

impl MapObjectives {
    /// All cabinets.
    #[must_use]
    pub fn cabinets(&self) -> &[Cabinet] {
        &self.cabinets
    }

    /// `true` when `cabinet` belongs to a territory region currently cut off from HQ supply.
    #[must_use]
    pub fn cabinet_cut_off(&self, cabinet: &Cabinet) -> bool {
        cabinet
            .region_id
            .as_deref()
            .and_then(|id| self.regions.by_id(id))
            .is_some_and(|(_, r)| r.cut_off)
    }

    /// Take up to `amount` from cabinet `index`'s pool (`self->health -= ..` in `heal_touch` /
    /// `ammo_touch`); returns how much was taken. Unlimited cabinets always give `amount`.
    pub fn draw_cabinet(&mut self, index: usize, amount: i32) -> i32 {
        let Some(c) = self.cabinets.get_mut(index) else {
            return 0;
        };
        let amount = amount.max(0);
        if c.infinite() {
            return amount;
        }
        let taken = amount.min(c.stock.max(0));
        c.stock -= taken;
        taken
    }

    /// `trigger_heal_think` / `trigger_ammo_think`: every `HEALTH_REGENTIME` / `AMMO_REGENTIME`
    /// a finite pool regains one point, up to its total.
    pub fn regen_cabinets(&mut self, now_ms: i32) {
        for c in &mut self.cabinets {
            if c.infinite() || now_ms < c.next_regen_ms {
                continue;
            }
            let period = if c.health {
                HEALTH_REGEN_MS
            } else {
                AMMO_REGEN_MS
            };
            c.next_regen_ms = now_ms.saturating_add(period);
            if c.stock < c.total {
                c.stock += 1;
            }
        }
    }

    pub(super) fn push_cabinet_entity_states(&self, out: &mut Vec<(EntityState, Vec3, Vec3)>) {
        for c in &self.cabinets {
            let Some(number) = c.entity else {
                continue;
            };
            let cut_off = self.cabinet_cut_off(c);
            let angles = Vec3::new(0.0, c.yaw_deg, 0.0);
            let mut es = EntityState {
                number,
                e_type: if c.health { ET_CABINET_H } else { ET_CABINET_A },
                on_fire_start: if cut_off { 0 } else { c.stock },
                on_fire_end: c.total,
                ..Default::default()
            };
            es.pos.tr_base = c.origin;
            es.apos.tr_base = angles;
            es.origin = c.origin;
            es.angles = angles;
            if c.static_stand {
                es.density = NATIVE_CABINET_STATIC_STAND_DENSITY;
            } else {
                es.solid = encode_box_solid(CABINET_MINS, CABINET_MAXS);
            }
            out.push((es, CABINET_MINS, CABINET_MAXS));
        }
    }
}

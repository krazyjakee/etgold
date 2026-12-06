use super::*;

const ENTS: &str = r#"
{ "classname" "egw_objective" "objective_id" "dish" "objective_name" "Radar Hill dish"
  "origin" "100 0 0" "angle" "90" "kind" "destructible" "team" "owner" "region_id" "radar"
  "effect" "radar_intel" "solid_boxes" "-10 -20 0 10 20 64" "model_built" "models/a.glb" }
{ "classname" "egw_objective" "objective_id" "cp" "kind" "constructible" "team" "allies"
  "origin" "1000 0 0" "effect" "command_post" "region_id" "mill" "build_time_ms" "1000" }
{ "classname" "misc_cabinet_health" "origin" "0 0 0" }
"#;

#[test]
fn parse_build_destroy_and_gates() {
    let mut m = MapObjectives::from_entity_string(ENTS);
    assert_eq!(m.objectives().len(), 2);
    assert_eq!(m.cabinets().len(), 1);
    assert!(m.is_operational("dish"));
    assert!(!m.is_operational("cp"));
    assert!(m.is_operational("unknown"));
    // Rotated box: local y extent 20 lies along world -x.
    let dish = &m.objectives()[0].def;
    assert!(dish.distance_to(Vec3::new(100.0 - 19.0, 0.0, 10.0)) < 1e-3);
    assert!(dish.overlaps_aabb(Vec3::new(75.0, -5.0, 0.0), Vec3::new(85.0, 5.0, 10.0)));
    assert!(!dish.overlaps_aabb(Vec3::new(100.0, 15.0, 0.0), Vec3::new(110.0, 25.0, 10.0)));
    assert!(m.contribute_build(1, EntityTeam::Axis, 500, 0).is_none());
    assert_eq!(
        m.contribute_build(1, EntityTeam::Allies, 600, 0),
        Some(BuildOutcome::Progress(0.6))
    );
    assert_eq!(
        m.contribute_build(1, EntityTeam::Allies, 600, 10),
        Some(BuildOutcome::Completed)
    );
    assert!(m.is_operational("cp"));
    assert_eq!(m.command_post_gates(), vec![("mill".to_owned(), false)]);
    assert_eq!(
        m.apply_blast(Vec3::new(1000.0, 0.0, 0.0), EntityTeam::Axis, true),
        Vec::<usize>::new()
    );
    assert_eq!(
        m.apply_blast(Vec3::new(1000.0, 0.0, 0.0), EntityTeam::Axis, false),
        vec![1]
    );
    assert!(!m.is_operational("cp"));
}

#[test]
fn construction_charge_cost_follows_chargebarreq() {
    let ents = r#"
{ "classname" "egw_objective" "objective_id" "a" "kind" "constructible" "team" "allies"
  "origin" "0 0 0" "build_time_ms" "10000" }
{ "classname" "egw_objective" "objective_id" "b" "kind" "constructible" "team" "allies"
  "origin" "500 0 0" "build_time_ms" "10000" "chargebarreq" "0.5" }
{ "classname" "egw_objective" "objective_id" "c" "kind" "constructible" "team" "allies"
  "origin" "900 0 0" "chargebarreq" "nan" }
"#;
    let m = MapObjectives::from_entity_string(ents);
    assert_eq!(m.objectives()[0].def.charge_bar_req, DEFAULT_CHARGE_BAR_REQ);
    assert_eq!(m.objectives()[1].def.charge_bar_req, 0.5);
    assert_eq!(m.objectives()[2].def.charge_bar_req, DEFAULT_CHARGE_BAR_REQ);
    // A full build (10 s) costs `chargebarreq` whole 30 s engineer bars, per tick.
    assert!((m.build_charge_cost_ms(0, 30_000, 10_000) - 30_000.0).abs() < 1e-2);
    assert!((m.build_charge_cost_ms(0, 30_000, 50) - 150.0).abs() < 1e-3);
    assert!((m.build_charge_cost_ms(1, 30_000, 50) - 75.0).abs() < 1e-3);
    assert_eq!(m.build_charge_cost_ms(99, 30_000, 50), 0.0);
}

#[test]
fn idle_partial_construction_decays_after_30_seconds() {
    let mut m = MapObjectives::from_entity_string(ENTS);
    let _ = m.drain_events();
    assert_eq!(
        m.contribute_build(1, EntityTeam::Allies, 400, 1_000),
        Some(BuildOutcome::Progress(0.4))
    );
    assert!(m.objectives()[1].under_construction());
    // Still within CONSTRUCT_PREDECAY_TIME of the last work.
    assert!(
        m.decay_stale(1_000 + CONSTRUCT_PREDECAY_TIME_MS - 1)
            .is_empty()
    );
    assert!(m.objectives()[1].under_construction());
    // Work resets the decay clock.
    m.contribute_build(1, EntityTeam::Allies, 100, 20_000);
    assert!(m.decay_stale(1_000 + CONSTRUCT_PREDECAY_TIME_MS).is_empty());
    let _ = m.drain_events();
    assert_eq!(m.decay_stale(20_000 + CONSTRUCT_PREDECAY_TIME_MS), vec![1]);
    assert_eq!(m.objectives()[1].progress, 0.0);
    assert!(!m.objectives()[1].under_construction());
    assert!(!m.objectives()[1].is_built());
    assert_eq!(
        m.drain_events(),
        vec![ObjectiveEvent::Decayed {
            index: 1,
            team: EntityTeam::Allies
        }]
    );
    // Nothing left to decay.
    assert!(m.decay_stale(200_000).is_empty());
}

#[test]
fn cabinets_network_their_pool_and_regenerate() {
    let ents = r#"
{ "classname" "misc_cabinet_health" "origin" "10 20 30" "angle" "90" "static_stand" "1" }
{ "classname" "misc_cabinet_supply" "origin" "0 0 0" "ammototal" "4" "ammorate" "2" }
{ "classname" "misc_cabinet_health" "origin" "0 0 0" "healrate" "junk" "healtotal" "-5" }
"#;
    let mut m = MapObjectives::from_entity_string(ents);
    let cabs = m.cabinets();
    assert_eq!(cabs.len(), 3);
    assert_eq!((cabs[0].rate, cabs[0].total), (20, CABINET_INFINITE_STOCK));
    assert_eq!((cabs[1].rate, cabs[1].total, cabs[1].stock), (2, 4, 4));
    assert_eq!((cabs[2].rate, cabs[2].total), (20, CABINET_INFINITE_STOCK));
    assert!(cabs[0].static_stand && !cabs[1].static_stand);

    let states = m.entity_states();
    assert_eq!(states.len(), 3);
    let (health, _, _) = &states[0];
    assert_eq!(health.e_type, ET_CABINET_H);
    assert_eq!(health.number, OBJECTIVE_ENTITY_BASE);
    assert_eq!(health.origin, Vec3::new(10.0, 20.0, 30.0));
    assert_eq!(health.angles.y, 90.0);
    assert_eq!(
        (health.on_fire_start, health.on_fire_end),
        (CABINET_INFINITE_STOCK, CABINET_INFINITE_STOCK)
    );
    // Baked stand: packs only, not solid.
    assert_eq!(health.density, NATIVE_CABINET_STATIC_STAND_DENSITY);
    assert_eq!(health.solid, 0);
    let (ammo, _, _) = &states[1];
    assert_eq!(ammo.e_type, ET_CABINET_A);
    assert_eq!((ammo.on_fire_start, ammo.on_fire_end), (4, 4));
    assert_ne!(ammo.solid, 0);

    // Unlimited cabinets always give; finite pools drain and regenerate one per period.
    assert_eq!(m.draw_cabinet(0, 20), 20);
    assert_eq!(m.draw_cabinet(1, 3), 3);
    assert_eq!(m.draw_cabinet(1, 3), 1);
    assert_eq!(m.draw_cabinet(1, 3), 0);
    assert_eq!(m.entity_states()[1].0.on_fire_start, 0);
    m.regen_cabinets(0);
    assert_eq!(m.cabinets()[1].stock, 1);
    m.regen_cabinets(AMMO_REGEN_MS - 1);
    assert_eq!(m.cabinets()[1].stock, 1);
    m.regen_cabinets(AMMO_REGEN_MS);
    assert_eq!(m.cabinets()[1].stock, 2);
    assert_eq!(m.cabinets()[0].stock, CABINET_INFINITE_STOCK);
}

#[test]
fn requires_objectives_gates_stages_and_targets_parse() {
    let ents = r#"
{ "classname" "egw_objective" "objective_id" "gate" "objective_name" "Main Gate"
  "origin" "0 0 0" "kind" "destructible" "team" "axis" "rebuildable" "0"
  "on_destroyed_target" "gate_door, alarm_speaker"
  "announce_destroyed" "The Main Gate has been breached!"
  "vo_destroyed_allies" "allies_hq_objective_destroyed"
  "vo_destroyed_axis" "none" }
{ "classname" "egw_objective" "objective_id" "bridge" "objective_name" "Assault Bridge"
  "origin" "500 0 0" "kind" "constructible" "team" "allies" "build_time_ms" "1000"
  "requires_objectives" "gate"
  "on_built_target" "bridge_relay"
  "announce_built" "Allies built the Assault Bridge!" }
{ "classname" "egw_objective" "objective_id" "bunker" "objective_name" "Inner Bunker"
  "origin" "1000 0 0" "kind" "destructible" "team" "axis" "rebuildable" "0"
  "requires_objectives" "gate; bridge" }
"#;
    let mut m = MapObjectives::from_entity_string(ents);
    assert_eq!(m.objectives().len(), 3);
    assert_eq!(
        m.objectives()[0].def.on_destroyed_target,
        vec!["gate_door".to_owned(), "alarm_speaker".to_owned()]
    );
    assert_eq!(
        m.objectives()[0].def.announce_destroyed.as_deref(),
        Some("The Main Gate has been breached!")
    );
    assert_eq!(
        m.objectives()[0].def.vo_destroyed_axis.as_deref(),
        Some("none")
    );
    assert_eq!(
        m.objectives()[1].def.on_built_target,
        vec!["bridge_relay".to_owned()]
    );

    // Stage 1 (gate) is unlocked; stages 2 (bridge) and 3 (bunker) are locked.
    assert!(m.can_destroy(0, EntityTeam::Allies, false));
    assert!(!m.can_build(1, EntityTeam::Allies));
    assert!(!m.can_destroy(2, EntityTeam::Allies, false));
    assert!(
        m.contribute_build(1, EntityTeam::Allies, 1000, 100)
            .is_none()
    );
    assert!(
        m.apply_blast(Vec3::new(1000.0, 0.0, 0.0), EntityTeam::Allies, false)
            .is_empty()
    );

    // Blowing gate unlocks bridge, but bunker still requires bridge.
    assert_eq!(
        m.apply_blast(Vec3::ZERO, EntityTeam::Allies, false),
        vec![0]
    );
    assert!(m.is_objective_complete("gate"));
    assert!(m.can_build(1, EntityTeam::Allies));
    assert!(!m.can_destroy(2, EntityTeam::Allies, false));

    // Building bridge unlocks bunker.
    assert_eq!(
        m.contribute_build(1, EntityTeam::Allies, 1000, 200),
        Some(BuildOutcome::Completed)
    );
    assert!(m.is_objective_complete("bridge"));
    assert!(m.can_destroy(2, EntityTeam::Allies, false));
    assert_eq!(
        m.apply_blast(Vec3::new(1000.0, 0.0, 0.0), EntityTeam::Allies, false),
        vec![2]
    );
    assert_eq!(
        m.win_objective_winner(&["bunker".to_owned()], Some(EntityTeam::Axis)),
        Some(EntityTeam::Allies)
    );
}

#[test]
fn carryable_pickup_drop_return_and_multi_count_dropoff_completion() {
    let ents = r#"
{ "classname" "egw_objective" "objective_id" "vault_door" "origin" "0 0 0"
  "kind" "destructible" "team" "axis" "rebuildable" "0" }
{ "classname" "egw_carryable" "objective_id" "gold_crate" "objective_name" "Gold Crate"
  "carryable_id" "gold" "team" "allies" "origin" "200 0 0" "radius" "48"
  "model" "models/gold_crate.glb" "return_secs" "10" "respawn_on_capture" "1"
  "requires_objectives" "vault_door"
  "on_pickup_target" "alarm_on" "on_return_target" "alarm_off"
  "on_capture_target" "truck_load" }
{ "classname" "egw_dropoff_zone" "objective_id" "gold_delivery" "objective_name" "Truck"
  "carryable_id" "gold" "team" "allies" "count_target" "2"
  "origin" "800 0 0" "radius" "96" "requires_objectives" "vault_door"
  "on_complete_target" "truck_depart" }
{ "classname" "egw_objective" "objective_id" "escape_bridge" "origin" "1200 0 0"
  "kind" "constructible" "team" "allies" "build_time_ms" "1000"
  "requires_objectives" "gold_delivery" }
"#;
    let mut m = MapObjectives::from_entity_string(ents);
    m.set_model_cs_indices(vec![7]);
    assert_eq!(m.carryables().len(), 1);
    assert_eq!(m.dropoff_zones().len(), 1);
    assert_eq!(m.carryables()[0].def.return_time_ms, 10_000);
    assert_eq!(m.model_paths(), &["models/gold_crate.glb".to_owned()]);

    // Locked before vault_door is destroyed: cannot pick up and no ET_ITEM emitted.
    assert!(
        m.try_touch_carryable(1, EntityTeam::Allies, Vec3::new(200.0, 0.0, 0.0), 1_000)
            .is_none()
    );
    assert!(
        !m.entity_states()
            .iter()
            .any(|(es, ..)| es.e_type == ET_ITEM)
    );

    // Blow vault_door -> gold crate unlocks and emits ET_ITEM with modelindex2 = 7.
    assert!(m.destroy(0, EntityTeam::Allies));
    let item = m
        .entity_states()
        .into_iter()
        .find(|(es, ..)| es.e_type == ET_ITEM)
        .expect("unlocked carryable should emit ET_ITEM")
        .0;
    assert_eq!(item.modelindex, ITEM_RED_FLAG);
    assert_eq!(item.modelindex2, 7);

    // Axis cannot steal Allied carryable.
    assert!(
        m.try_touch_carryable(2, EntityTeam::Axis, Vec3::new(200.0, 0.0, 0.0), 1_000)
            .is_none()
    );

    // Allies pick it up -> item disappears from world, carrier holds it.
    assert_eq!(
        m.try_touch_carryable(1, EntityTeam::Allies, Vec3::new(200.0, 0.0, 0.0), 1_000),
        Some(CarryableTouchResult::PickedUp {
            index: 0,
            powerup_slot: PW_REDFLAG,
            item_index: ITEM_RED_FLAG,
        })
    );
    assert_eq!(m.carried_by(1), Some(0));
    assert!(
        !m.entity_states()
            .iter()
            .any(|(es, ..)| es.e_type == ET_ITEM)
    );

    // Voluntary drop -> cannot immediately re-pickup within cooldown, Axis defender returns it.
    assert_eq!(
        m.drop_carried_by(1, Some(Vec3::new(400.0, 0.0, 0.0)), 2_000, true),
        Some(0)
    );
    assert!(
        m.try_touch_carryable(1, EntityTeam::Allies, Vec3::new(400.0, 0.0, 0.0), 2_500)
            .is_none()
    );
    assert_eq!(
        m.try_touch_carryable(2, EntityTeam::Axis, Vec3::new(400.0, 0.0, 0.0), 2_600),
        Some(CarryableTouchResult::Returned { index: 0 })
    );
    assert_eq!(m.carryables()[0].state, CarryableState::AtHome);

    // Pick up again, drop on death, and let auto-return timeout expire.
    assert!(
        m.try_touch_carryable(1, EntityTeam::Allies, Vec3::new(200.0, 0.0, 0.0), 3_000)
            .is_some()
    );
    assert!(m.drop_carryable(0, Vec3::new(500.0, 0.0, 0.0), 4_000, None));
    assert!(m.tick_carryable_timeouts(13_999).is_empty());
    assert_eq!(m.tick_carryable_timeouts(14_000), vec![0]);
    assert_eq!(m.carryables()[0].state, CarryableState::AtHome);

    // Deliver 1st crate: count = 1/2, crate respawns at home, escape_bridge stays locked.
    assert!(
        m.try_touch_carryable(1, EntityTeam::Allies, Vec3::new(200.0, 0.0, 0.0), 15_000)
            .is_some()
    );
    assert_eq!(
        m.try_deliver_carryable(1, EntityTeam::Allies, Vec3::new(800.0, 0.0, 0.0)),
        Some(DeliveryResult {
            carryable_index: 0,
            zone_index: 0,
            zone_completed: false,
        })
    );
    assert_eq!(m.dropoff_zones()[0].delivered, 1);
    assert_eq!(m.carryables()[0].state, CarryableState::AtHome);
    assert!(!m.is_objective_complete("gold_delivery"));
    assert!(!m.can_build(1, EntityTeam::Allies));
    assert_eq!(
        m.win_objective_winner(&["gold_delivery".to_owned()], None),
        None
    );

    // Deliver 2nd crate: dropoff completes, crate is Captured, escape_bridge unlocks.
    assert!(
        m.try_touch_carryable(1, EntityTeam::Allies, Vec3::new(200.0, 0.0, 0.0), 16_000)
            .is_some()
    );
    assert_eq!(
        m.try_deliver_carryable(1, EntityTeam::Allies, Vec3::new(800.0, 0.0, 0.0)),
        Some(DeliveryResult {
            carryable_index: 0,
            zone_index: 0,
            zone_completed: true,
        })
    );
    assert!(m.is_objective_complete("gold_delivery"));
    assert_eq!(m.carryables()[0].state, CarryableState::Captured);
    assert!(m.can_build(1, EntityTeam::Allies));
    assert_eq!(
        m.win_objective_winner(&["gold_delivery".to_owned()], None),
        Some(EntityTeam::Allies)
    );
}

#[test]
fn dropoff_zone_supports_inline_brush_bounds() {
    let ents = r#"
{ "classname" "egw_carryable" "objective_id" "docs" "team" "allies" "origin" "0 0 0" }
{ "classname" "egw_dropoff_zone" "objective_id" "docs" "team" "allies" "model" "*3" }
"#;
    let mut m = MapObjectives::from_entity_string(ents);
    m.resolve_dropoff_inline_bounds(|model| {
        (model == 3).then_some((Vec3::new(500.0, -50.0, 0.0), Vec3::new(600.0, 50.0, 100.0)))
    });
    assert_eq!(m.dropoff_zones()[0].center(), Vec3::new(550.0, 0.0, 50.0));
    assert!(
        m.try_touch_carryable(0, EntityTeam::Allies, Vec3::ZERO, 100)
            .is_some()
    );
    assert!(
        m.try_deliver_carryable(0, EntityTeam::Allies, Vec3::new(200.0, 0.0, 0.0))
            .is_none()
    );
    assert_eq!(
        m.try_deliver_carryable(0, EntityTeam::Allies, Vec3::new(550.0, 0.0, 32.0)),
        Some(DeliveryResult {
            carryable_index: 0,
            zone_index: 0,
            zone_completed: true,
        })
    );
    assert!(m.is_objective_complete("docs"));
}

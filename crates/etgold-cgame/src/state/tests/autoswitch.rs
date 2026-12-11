use super::*;

#[test]
fn cg_autoswitch_respects_all_modes_on_weapon_and_ammo_pickups() {
    let clipmap = ClipMap::empty();
    let make_ps = |weapons: &[WeaponId], active: WeaponId, ev_seq: i32, item_idx: i32| {
        let mut ps = PlayerState {
            client_num: 0,
            command_time: 1000 + ev_seq * 50,
            weapon: active.as_i32(),
            event_sequence: ev_seq,
            ..PlayerState::default()
        };
        ps.stats[0] = 100;
        for &w in weapons {
            let id = w.as_i32() as usize;
            ps.weapons[id / 32] |= 1 << (id % 32);
            ps.ammo[id] = 30;
            ps.ammoclip[id] = 30;
        }
        if ev_seq > 0 {
            let slot = ((ev_seq - 1) & 3) as usize;
            ps.events[slot] = EntityEvent::ItemPickup.as_raw();
            ps.event_parms[slot] = item_idx;
        }
        ps
    };

    let run_pickup = |mode: i32,
                      initial_weaps: &[WeaponId],
                      current: WeaponId,
                      after_weaps: &[WeaponId],
                      item_idx: i32|
     -> u8 {
        let mut rt = CGameRuntime::default();
        rt.update_cvars(&|name| (name == "cg_autoswitch").then(|| mode.to_string()));
        assert_eq!(rt.auto_switch, mode);

        // Frame 1: initial loadout, no pickup event.
        rt.on_snapshot(Arc::new(Snapshot {
            server_time: 1000,
            message_num: 1,
            valid: true,
            player_state: make_ps(initial_weaps, current, 0, 0),
            ..Snapshot::default()
        }))
        .unwrap();
        rt.tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1000,
                ..CGameFrameInput::default()
            },
        )
        .unwrap();

        // Frame 2: player picks up `item_idx`.
        rt.on_snapshot(Arc::new(Snapshot {
            server_time: 1050,
            message_num: 2,
            valid: true,
            player_state: make_ps(after_weaps, current, 1, item_idx),
            ..Snapshot::default()
        }))
        .unwrap();
        rt.tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1050,
                ..CGameFrameInput::default()
            },
        )
        .unwrap();
        rt.user_cmd_value().weapon
    };

    let mp40_item = crate::items::item_by_classname("weapon_mp40").unwrap().0 as i32;
    let luger_item = crate::items::item_by_classname("weapon_luger").unwrap().0 as i32;
    let ammo_9mm_item = crate::items::item_by_classname("ammo_9mm").unwrap().0 as i32;

    // Mode 0 (Off): never switches even when picking up a new better weapon (MP40 over Luger).
    assert_eq!(
        run_pickup(
            0,
            &[WeaponId::Luger],
            WeaponId::Luger,
            &[WeaponId::Luger, WeaponId::Mp40],
            mp40_item
        ),
        WeaponId::Luger.as_i32() as u8
    );

    // Mode 1 (Always): switches even to an already-owned weaker weapon (Luger over MP40).
    assert_eq!(
        run_pickup(
            1,
            &[WeaponId::Luger, WeaponId::Mp40],
            WeaponId::Mp40,
            &[WeaponId::Luger, WeaponId::Mp40],
            luger_item
        ),
        WeaponId::Luger.as_i32() as u8
    );

    // Mode 1 (Always): ammo pickups (`IT_AMMO`) must never trigger weapon switches.
    assert_eq!(
        run_pickup(
            1,
            &[WeaponId::Knife, WeaponId::Luger],
            WeaponId::Knife,
            &[WeaponId::Knife, WeaponId::Luger],
            ammo_9mm_item
        ),
        WeaponId::Knife.as_i32() as u8
    );

    // Mode 0 (Off): swapping the currently held weapon via `+activate` (`selectedWeaponDropped`)
    // still updates `weapon_select` to the newly picked weapon.
    let thompson_item = crate::items::item_by_classname("weapon_thompson")
        .unwrap()
        .0 as i32;
    assert_eq!(
        run_pickup(
            0,
            &[WeaponId::Luger, WeaponId::Mp40],
            WeaponId::Mp40,
            &[WeaponId::Luger, WeaponId::Thompson],
            thompson_item
        ),
        WeaponId::Thompson.as_i32() as u8
    );

    // Mode 2 (If new): switches to newly acquired Luger over MP40, skips already-owned MP40.
    assert_eq!(
        run_pickup(
            2,
            &[WeaponId::Mp40],
            WeaponId::Mp40,
            &[WeaponId::Luger, WeaponId::Mp40],
            luger_item
        ),
        WeaponId::Luger.as_i32() as u8
    );
    assert_eq!(
        run_pickup(
            2,
            &[WeaponId::Luger, WeaponId::Mp40],
            WeaponId::Luger,
            &[WeaponId::Luger, WeaponId::Mp40],
            mp40_item
        ),
        WeaponId::Luger.as_i32() as u8
    );

    // Mode 3 (If better): switches to already-owned MP40 over Luger, skips weaker Luger.
    assert_eq!(
        run_pickup(
            3,
            &[WeaponId::Luger, WeaponId::Mp40],
            WeaponId::Luger,
            &[WeaponId::Luger, WeaponId::Mp40],
            mp40_item
        ),
        WeaponId::Mp40.as_i32() as u8
    );
    assert_eq!(
        run_pickup(
            3,
            &[WeaponId::Mp40],
            WeaponId::Mp40,
            &[WeaponId::Luger, WeaponId::Mp40],
            luger_item
        ),
        WeaponId::Mp40.as_i32() as u8
    );

    // Mode 4 (New or better): switches for either new (Luger) or better (MP40).
    assert_eq!(
        run_pickup(
            4,
            &[WeaponId::Mp40],
            WeaponId::Mp40,
            &[WeaponId::Luger, WeaponId::Mp40],
            luger_item
        ),
        WeaponId::Luger.as_i32() as u8
    );
    assert_eq!(
        run_pickup(
            4,
            &[WeaponId::Luger, WeaponId::Mp40],
            WeaponId::Luger,
            &[WeaponId::Luger, WeaponId::Mp40],
            mp40_item
        ),
        WeaponId::Mp40.as_i32() as u8
    );
}

#[test]
fn pickup_autoswitch_guards_reloads_scoped_riflenade_and_uses_bank_order() {
    // `CG_ItemPickup` guards for reload, scoped, riflenade, and bank-ordered priority.
    fn make_ctx(ps: &PlayerState) -> WeaponSelectContext<'_> {
        WeaponSelectContext {
            ps,
            snap_ps: ps,
            time: 2_000,
            silenced_side_arm: 0,
            zoomed_binoc: false,
            water_level: 0,
            pronedelay: 0,
            crouch_eye_in_water: false,
        }
    }
    let mask_of = |weapons: &[WeaponId]| {
        let mut m = [0_i32; 2];
        for &w in weapons {
            let id = w.as_i32();
            m[(id >> 5) as usize] |= 1 << (id & 31);
        }
        m
    };

    let mp40_item = crate::items::item_by_classname("weapon_mp40").unwrap().1;
    let panzer_item = crate::items::item_by_classname("weapon_panzerfaust")
        .unwrap()
        .1;
    let kar98_item = crate::items::item_by_classname("weapon_kar98Rifle")
        .unwrap()
        .1;
    let garand_scope_item = crate::items::item_by_classname("weapon_garandRifleScope")
        .unwrap()
        .1;

    // 1. Reloading suppresses autoswitch even on mode 1.
    let mut reloading_ps = PlayerState {
        weapon: WeaponId::Luger.as_i32(),
        weaponstate: WEAPON_RELOADING,
        weapons: mask_of(&[WeaponId::Luger, WeaponId::Mp40]),
        ..PlayerState::default()
    };
    let mut sel = WeaponSelection {
        weapon_select: WeaponId::Luger.as_i32(),
        ..WeaponSelection::default()
    };
    let mut console = Vec::new();
    handle_pickup_autoswitch(
        1,
        mask_of(&[WeaponId::Luger]),
        &mut sel,
        &make_ctx(&reloading_ps),
        EntityEvent::ItemPickup,
        Some(mp40_item),
        &mut console,
    );
    assert_eq!(sel.weapon_select, WeaponId::Luger.as_i32());

    // 2. Scoped weapon pickup never autoswitches.
    reloading_ps.weaponstate = 0;
    reloading_ps.weapons = mask_of(&[WeaponId::Luger, WeaponId::GarandScope]);
    handle_pickup_autoswitch(
        1,
        mask_of(&[WeaponId::Luger]),
        &mut sel,
        &make_ctx(&reloading_ps),
        EntityEvent::ItemPickup,
        Some(garand_scope_item),
        &mut console,
    );
    assert_eq!(sel.weapon_select, WeaponId::Luger.as_i32());

    // 3. Holding a rifle grenade (`WP_GPG40`) does not autoswitch to a picked rifle (`WP_KAR98`).
    let rn_ps = PlayerState {
        weapon: WeaponId::Gpg40.as_i32(),
        weapons: mask_of(&[WeaponId::Gpg40, WeaponId::Kar98]),
        ..PlayerState::default()
    };
    let mut rn_sel = WeaponSelection {
        weapon_select: WeaponId::Gpg40.as_i32(),
        ..WeaponSelection::default()
    };
    handle_pickup_autoswitch(
        1,
        mask_of(&[WeaponId::Gpg40]),
        &mut rn_sel,
        &make_ctx(&rn_ps),
        EntityEvent::ItemPickup,
        Some(kar98_item),
        &mut console,
    );
    assert_eq!(rn_sel.weapon_select, WeaponId::Gpg40.as_i32());

    // 4. Mode 3 ("If better") compares weapon banks: MP40 and Panzerfaust share bank 2, so
    // picking up Panzerfaust while holding MP40 does NOT switch.
    let bank_ps = PlayerState {
        weapon: WeaponId::Mp40.as_i32(),
        weapons: mask_of(&[WeaponId::Mp40, WeaponId::Panzerfaust]),
        ..PlayerState::default()
    };
    let mut bank_sel = WeaponSelection {
        weapon_select: WeaponId::Mp40.as_i32(),
        ..WeaponSelection::default()
    };
    handle_pickup_autoswitch(
        3,
        mask_of(&[WeaponId::Mp40, WeaponId::Panzerfaust]),
        &mut bank_sel,
        &make_ctx(&bank_ps),
        EntityEvent::ItemPickup,
        Some(panzer_item),
        &mut console,
    );
    assert_eq!(bank_sel.weapon_select, WeaponId::Mp40.as_i32());
}

//! Server-side player animation on the wire: `legsAnim` / `torsoAnim`, `angles2[YAW]` and the
//! client fallback when no animation script is available (parity audit E1, #170).

use etgold_net::{EntityState, UserCmd};
use etgold_physics::bg_classes::{PC_ENGINEER, WP_KNIFE, WP_KNIFE_KABAR};
use etgold_physics::{EntityFlags, PmFlags, angle_vectors};
use glam::Vec3;

use super::{
    HitscanShot, NativeVehicleGameHost, TestBridge, bullet_weapon_params, duel_test_world,
    test_host, think,
};
use crate::game_abi::{GameEngineBridge, GameHost};

const CHAR: &str = r#"characterDef
{
    mesh            "models/players/temperate/axis/soldier/body.mdm"
    animationgroup  "animations/human_base.anim"
    animationscript "animations/scripts/human_base.script"
}"#;

const GROUP: &str = r#"animgroup
{
    animfile "animations/human/base/body.mdx"
    {
        #include "animations/human/base/body.aninc"
    }
}"#;

const ANINC: &str = "
        death_1         0   20  0   20  0   0   0   50
        wounded_idle    20  10  10  20  0   0   0   0
        stand_mg        30  10  10  20  0   0   0   0
        run_mg          40  10  10  20  100 0   0   0
        strafe_r        50  10  10  20  100 0   0   0
        revive          60  30  0   20  0   0   0   50
";

const SCRIPT: &str = r#"
ANIMATIONS
STATE COMBAT
{
    idle
    {
        default
        {
            both stand_mg
        }
    }
    run
    {
        default
        {
            legs run_mg torso stand_mg
        }
    }
    straferight
    {
        default
        {
            legs strafe_r torso stand_mg
        }
    }
    fallen
    {
        default
        {
            both wounded_idle
        }
    }
}
EVENTS
death
{
    default
    {
        both death_1
    }
}
revive
{
    default
    {
        both revive
    }
}
"#;

fn bridge_with_anims() -> TestBridge {
    let mut bridge = TestBridge::new(duel_test_world());
    bridge.add_vfs_file("characters/temperate/axis/soldier.char", CHAR.as_bytes());
    bridge.add_vfs_file("animations/human_base.anim", GROUP.as_bytes());
    bridge.add_vfs_file("animations/human/base/body.aninc", ANINC.as_bytes());
    bridge.add_vfs_file("animations/scripts/human_base.script", SCRIPT.as_bytes());
    bridge
}

fn player_es(host: &NativeVehicleGameHost, cid: i32) -> EntityState {
    host.snapshot_entities()
        .into_iter()
        .find(|e| e.number == cid)
        .expect("player entity")
}

fn anim_name(host: &NativeVehicleGameHost, networked: i32) -> String {
    host.player_anims
        .as_ref()
        .and_then(|set| set.animations.get(networked))
        .map(|a| a.name.clone())
        .unwrap_or_default()
}

fn move_for(
    host: &mut NativeVehicleGameHost,
    bridge: &mut TestBridge,
    cid: i32,
    from: i32,
    to: i32,
    cmd: UserCmd,
) {
    let mut t = from;
    while t < to {
        t += 50;
        bridge.now_ms = t;
        think(
            host,
            bridge,
            cid,
            UserCmd {
                server_time: t,
                ..cmd
            },
        );
    }
}

#[test]
fn players_send_scripted_locomotion_death_and_revive_animation() {
    let mut bridge = bridge_with_anims();
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    assert!(host.player_anims.is_some(), "script loaded through the VFS");
    host.client_begin(0, &mut bridge).expect("axis");
    host.client_begin(1, &mut bridge).expect("allies");

    let run = UserCmd {
        forward_move: 127,
        ..Default::default()
    };
    move_for(&mut host, &mut bridge, 0, 0, 500, run);
    let es = player_es(&host, 0);
    assert_eq!(anim_name(&host, es.legs_anim), "run_mg");
    assert_eq!(anim_name(&host, es.torso_anim), "stand_mg");
    let ps = host.client_player_state(0);
    assert_eq!((ps.legs_anim, ps.torso_anim), (es.legs_anim, es.torso_anim));
    assert_eq!(es.ground_entity_num, ps.ground_entity_num);
    assert_eq!(es.pos.tr_delta, ps.velocity);
    assert!(es.pos.tr_delta.truncate().length() > 5.0);

    let strafe = UserCmd {
        right_move: 127,
        ..Default::default()
    };
    move_for(&mut host, &mut bridge, 0, 500, 1_000, strafe);
    let es = player_es(&host, 0);
    assert_eq!(anim_name(&host, es.legs_anim), "strafe_r");
    assert_ne!(es.angles2.y, 0.0, "legs turn with movementDir");

    // `player_die`: the death animation, then the wounded loop once it has played.
    host.kill_player(0, 1_000, bridge.collision_world());
    let es = player_es(&host, 0);
    assert_eq!(anim_name(&host, es.legs_anim), "death_1");
    assert_eq!(anim_name(&host, es.torso_anim), "death_1");
    move_for(&mut host, &mut bridge, 0, 1_000, 2_500, UserCmd::default());
    let es = player_es(&host, 0);
    assert_eq!(anim_name(&host, es.legs_anim), "wounded_idle");

    // `ReviveEntity`: `ANIM_ET_REVIVE`.
    host.revive_player(0, 2, 2_500);
    let es = player_es(&host, 0);
    assert_eq!(anim_name(&host, es.legs_anim), "revive");

    // A respawned player sends no animation until its first command has run.
    host.kill_player(0, 2_600, bridge.collision_world());
    host.respawn_player(0, 2_700);
    let es = player_es(&host, 0);
    assert_eq!((es.legs_anim, es.torso_anim), (0, 0));
    move_for(&mut host, &mut bridge, 0, 2_700, 3_000, UserCmd::default());
    let es = player_es(&host, 0);
    assert_eq!(anim_name(&host, es.legs_anim), "stand_mg");
}

#[test]
fn finishing_a_wounded_player_with_either_knife_replaces_the_loop_with_a_corpse() {
    for (attacker, victim, weapon) in [(0, 1, WP_KNIFE), (1, 0, WP_KNIFE_KABAR)] {
        let mut bridge = bridge_with_anims();
        let mut host = test_host();
        host.init(0, 1, false, &mut bridge).expect("init");
        host.client_begin(0, &mut bridge).expect("axis");
        host.client_begin(1, &mut bridge).expect("allies");
        host.set_player_class(victim, PC_ENGINEER);
        host.kill_player(victim, 0, bridge.collision_world());
        let death = player_es(&host, victim);
        assert_eq!(anim_name(&host, death.legs_anim), "death_1");
        move_for(&mut host, &mut bridge, victim, 0, 1_500, UserCmd::default());
        let wounded = player_es(&host, victim);
        assert_eq!(wounded.e_type, 1);
        assert_eq!(anim_name(&host, wounded.legs_anim), "wounded_idle");

        // One backstab from zero health crosses the original -75 cutoff, but not Legacy's -113.
        let yaw = host.players[&victim].pm_ps.view_angles.y;
        let angles = Vec3::new(65.0, yaw, 0.0);
        host.players
            .get_mut(&attacker)
            .expect("attacker")
            .pm_ps
            .view_angles = angles;
        let dir = angle_vectors(angles).0;
        let eye = wounded.pos.tr_base - dir * 44.0;
        let params = bullet_weapon_params(weapon).expect("knife");
        let knife = HitscanShot::for_bullet_weapon(weapon, params);
        host.apply_hitscan_shot(
            attacker,
            attacker,
            eye,
            dir,
            knife,
            2_000,
            bridge.collision_world(),
        );
        assert!((-104..=-100).contains(&host.players[&victim].health));

        // No intervening victim command: the next snapshot must already show a still corpse.
        let corpse = player_es(&host, victim);
        assert_eq!(corpse.e_type, 41);
        assert_eq!(corpse.modelindex, wounded.team_num);
        assert_eq!(corpse.modelindex2, PC_ENGINEER);
        assert_eq!(corpse.solid, 0);
        assert_ne!(corpse.e_flags & EntityFlags::DEAD.bits() as i32, 0);
        let pose = (death.legs_anim, death.torso_anim);
        assert_eq!((corpse.legs_anim, corpse.torso_anim), pose);
        let ps = host.client_player_state(victim);
        assert_ne!(ps.pm_flags & PmFlags::LIMBO.bits() as i32, 0);
        assert_eq!((ps.legs_anim, ps.torso_anim), pose);
        let tracked = host.tracked_entities(2_000);
        let body = tracked
            .iter()
            .find(|e| e.state.number == victim)
            .expect("corpse");
        assert!(!body.is_player);
        assert_eq!(body.state, corpse);

        host.revive_player(victim, 2, 2_050);
        move_for(
            &mut host,
            &mut bridge,
            victim,
            2_050,
            2_500,
            UserCmd::default(),
        );
        assert_eq!(player_es(&host, victim).e_type, 41);
        host.respawn_player(victim, 2_600);
        let alive = player_es(&host, victim);
        assert_eq!(alive.e_type, 1);
        assert_eq!(alive.e_flags & EntityFlags::DEAD.bits() as i32, 0);
        assert_ne!(
            (alive.e_flags ^ corpse.e_flags) & EntityFlags::TELEPORT_BIT.bits() as i32,
            0
        );
    }
}

#[test]
fn players_without_an_animation_script_leave_animation_to_the_client() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    assert!(host.player_anims.is_none());
    host.client_begin(0, &mut bridge).expect("axis");
    let run = UserCmd {
        forward_move: 127,
        ..Default::default()
    };
    move_for(&mut host, &mut bridge, 0, 0, 500, run);
    let es = player_es(&host, 0);
    assert_eq!((es.legs_anim, es.torso_anim), (0, 0));
    host.kill_player(0, 500, bridge.collision_world());
    let es = player_es(&host, 0);
    assert_eq!((es.legs_anim, es.torso_anim), (0, 0));
    host.tap_out(0, 1_500);
    let corpse = player_es(&host, 0);
    assert_eq!(corpse.e_type, 41);
    assert_eq!((corpse.legs_anim, corpse.torso_anim), (0, 0));
}

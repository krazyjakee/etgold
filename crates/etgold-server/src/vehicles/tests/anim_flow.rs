//! Server-side player animation on the wire: `legsAnim` / `torsoAnim`, `angles2[YAW]` and the
//! client fallback when no animation script is available (parity audit E1, #170).

use etgold_net::{EntityState, UserCmd};

use super::{NativeVehicleGameHost, TestBridge, duel_test_world, test_host, think};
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
}

mod combat;
mod items;
mod world_fx;

use etgold_net::EntityState;
use glam::Vec3;

use super::{EntityEvent, EventContext, EventDispatcher};
use crate::engine_api::CGameOutput;

impl EventDispatcher {
    /// `CG_EntityEvent`: the sounds, effects and HUD output of one decoded event.
    pub(super) fn emit_event_effects(
        &mut self,
        event: EntityEvent,
        parm: i32,
        ent: &EntityState,
        origin: Vec3,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        match event {
            EntityEvent::None
            | EntityEvent::MortarImpact
            | EntityEvent::MortarMiss
            | EntityEvent::Pain
            | EntityEvent::LoseHat
            | EntityEvent::Shake
            | EntityEvent::RumbleEfx
            | EntityEvent::OilSlickRemove
            | EntityEvent::BodyDp
            | EntityEvent::Step4
            | EntityEvent::Step8
            | EntityEvent::Step12
            | EntityEvent::Step16
            | EntityEvent::Unknown(_) => {}

            EntityEvent::NoAmmo
            | EntityEvent::WeaponSwitched
            | EntityEvent::EmptyClip
            | EntityEvent::FillClip
            | EntityEvent::FireWeapon
            | EntityEvent::FireWeaponB
            | EntityEvent::FireWeaponLastShot
            | EntityEvent::Mg42Fire
            | EntityEvent::MountedMg42Fire
            | EntityEvent::NoFireUnderwater
            | EntityEvent::Bullet
            | EntityEvent::BulletHitWall
            | EntityEvent::BulletHitFlesh
            | EntityEvent::Railtrail
            | EntityEvent::MissileHit
            | EntityEvent::MissileMiss
            | EntityEvent::MissileMissSmall
            | EntityEvent::MissileMissLarge
            | EntityEvent::GrenadeBounce
            | EntityEvent::GibPlayer
            | EntityEvent::Obituary
            | EntityEvent::WeapOverheat
            | EntityEvent::ChangeWeapon
            | EntityEvent::ChangeWeapon2
            | EntityEvent::GunSparks
            | EntityEvent::FlamethrowerEffect
            | EntityEvent::Spinup
            | EntityEvent::FireWeaponAaGun
            | EntityEvent::Mg42Fixed
            | EntityEvent::MortarEfx
            | EntityEvent::PlayerHit
            | EntityEvent::MissileFalling => {
                self.emit_combat_event(event, parm, ent, origin, ctx, out);
            }

            EntityEvent::Footstep
            | EntityEvent::FootstepMetal
            | EntityEvent::FootstepWood
            | EntityEvent::FootstepGrass
            | EntityEvent::FootstepGravel
            | EntityEvent::FootstepRoof
            | EntityEvent::FootstepSnow
            | EntityEvent::FootstepCarpet
            | EntityEvent::Footsplash
            | EntityEvent::Footwade
            | EntityEvent::Swim
            | EntityEvent::FallShort
            | EntityEvent::FallMedium
            | EntityEvent::FallFar
            | EntityEvent::FallNdie
            | EntityEvent::FallDmg10
            | EntityEvent::FallDmg15
            | EntityEvent::FallDmg25
            | EntityEvent::FallDmg50
            | EntityEvent::WaterTouch
            | EntityEvent::WaterLeave
            | EntityEvent::WaterUnder
            | EntityEvent::WaterClear
            | EntityEvent::ItemPickup
            | EntityEvent::ItemPickupQuiet
            | EntityEvent::GlobalItemPickup
            | EntityEvent::GeneralSound
            | EntityEvent::GeneralSoundVolume
            | EntityEvent::GlobalSound
            | EntityEvent::GlobalClientSound
            | EntityEvent::GlobalTeamSound
            | EntityEvent::StopStreamingSound
            | EntityEvent::PlayerRevive
            | EntityEvent::MedicCall
            | EntityEvent::DisguiseSound
            | EntityEvent::ShoveSound
            | EntityEvent::PopupMessage
            | EntityEvent::ArtyMessage
            | EntityEvent::AirstrikeMessage
            | EntityEvent::FlagIndicator => {
                self.emit_item_and_player_event(event, parm, ent, origin, ctx, out);
            }

            EntityEvent::Smoke
            | EntityEvent::Spark
            | EntityEvent::SparksElectric
            | EntityEvent::AlertSpeaker
            | EntityEvent::BuildDecayedSound
            | EntityEvent::FxSound
            | EntityEvent::Explode
            | EntityEvent::Rubble
            | EntityEvent::Debris
            | EntityEvent::Shard
            | EntityEvent::Junk
            | EntityEvent::Effect
            | EntityEvent::Emitter
            | EntityEvent::OilParticles
            | EntityEvent::OilSlick
            | EntityEvent::SnowFlurry
            | EntityEvent::Dust => {
                self.emit_world_fx_event(event, parm, ent, origin, ctx, out);
            }

            // Vanilla-only events without a ported effect: decoded (so they never show up as
            // unknown or as a look-alike event) and traced.
            EntityEvent::Jump
            | EntityEvent::ItemRespawn
            | EntityEvent::ItemPop
            | EntityEvent::PlayerTeleportIn
            | EntityEvent::PlayerTeleportOut
            | EntityEvent::Venom
            | EntityEvent::CrouchPain
            | EntityEvent::Death1
            | EntityEvent::Death2
            | EntityEvent::Death3
            | EntityEvent::PowerupQuad
            | EntityEvent::PowerupBattlesuit
            | EntityEvent::PowerupRegen
            | EntityEvent::DebugLine
            | EntityEvent::StopLoopingSound
            | EntityEvent::Taunt
            | EntityEvent::SnowOn
            | EntityEvent::SnowOff
            | EntityEvent::SpitHit
            | EntityEvent::SpitMiss
            | EntityEvent::Mg42Efx
            | EntityEvent::Flakgun1
            | EntityEvent::Flakgun2
            | EntityEvent::Flakgun3
            | EntityEvent::Flakgun4
            | EntityEvent::Exert1
            | EntityEvent::Exert2
            | EntityEvent::Exert3
            | EntityEvent::Concussive
            | EntityEvent::Popup
            | EntityEvent::PopupBook
            | EntityEvent::GivePage
            | EntityEvent::Mg42BulletHitFlesh
            | EntityEvent::Mg42BulletHitWall => {
                tracing::trace!(
                    target: "cg_events",
                    ?event,
                    parm,
                    entity = ent.number,
                    "vanilla-only event"
                );
            }
        }
    }
}

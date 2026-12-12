//! Per-building and per-household room furnishing recipes.

use std::collections::BTreeSet;

use glam::Vec2;

use super::super::super::props::PropKind;
use super::super::super::stock;
use super::super::super::terrain::{Household, Plot};
use super::super::decor::Decor;
use super::super::furniture::Gen;
use super::filler::{Fit, Placed, RoomFiller, Story, rot};
use super::hull_analyze::{Rect, Room};
use crate::noise::SplitMix64;

/// Furnish one room according to the plot and its occupants. `sniper` turns this
/// room into a sniper's nest (one upper room of a billeted house).
pub(super) fn furnish_room(
    plot: &Plot,
    room: &Room,
    story: Story,
    sniper: bool,
    avail: &BTreeSet<Decor>,
    rng: &mut SplitMix64,
) -> Vec<Placed> {
    let kind = plot.kind;
    // Keep-clear lanes known per building (model space).
    let lanes: Vec<Rect> = match kind {
        // Barn drive-through lane between the gable doors.
        PropKind::Barn => vec![Rect {
            lo: Vec2::new(-400.0, -104.0),
            hi: Vec2::new(400.0, 104.0),
        }],
        // Mill door lane, shaft and pit wheel.
        PropKind::Watermill => vec![
            Rect {
                lo: Vec2::new(-176.0, -300.0),
                hi: Vec2::new(-64.0, 300.0),
            },
            Rect {
                lo: Vec2::new(20.0, -64.0),
                hi: Vec2::new(400.0, 64.0),
            },
        ],
        // Motor-pool bays stay clear forward of the rear bench line (vehicles, spawns).
        PropKind::HqGarage => vec![Rect {
            lo: Vec2::new(-300.0, -200.0),
            hi: Vec2::new(300.0, 100.0),
        }],
        _ => Vec::new(),
    };
    let mut f = RoomFiller::new(room, lanes, avail);
    use Fit::{Gen as G, Prop as P, Stock as S};
    let helmet = if rng.next_f32() < 0.5 {
        Decor::HelmetAxis
    } else {
        Decor::HelmetAllied
    };
    // Reserve the defining objects before the generic furniture takes wall space.
    // The same clearance and optional-asset rules apply to every trade.
    if !room.upper {
        match plot.household {
            Some(Household::Baker) => {
                f.stove(rng);
                for d in [Decor::PlatformScale, Decor::SackPallet, Decor::SackTruck] {
                    let _ = f.floor(d, rng);
                }
                f.wall_items(&[G(Gen::Workbench)], rng);
            }
            Some(Household::Dairy) => {
                for d in [Decor::ButterChurn, Decor::MilkChurn, Decor::MilkChurn] {
                    let _ = f.floor(d, rng);
                }
            }
            Some(Household::Tailor | Household::Weaver) => {
                let machine = if plot.household == Some(Household::Tailor) {
                    Decor::SewingMachineTreadle
                } else {
                    Decor::SpinningWheel
                };
                let _ = f.floor(machine, rng);
                if let Some((p, yaw)) = f.against_wall(G(Gen::Desk), rng) {
                    if let Some(lamp) = f.has(Decor::OilLampTable) {
                        f.on_top(lamp, p + rot(Vec2::new(17.0, 2.0), yaw), 31.0, yaw);
                    }
                    f.on_top(
                        S(stock::BOOKS),
                        p + rot(Vec2::new(-8.0, 0.0), yaw),
                        31.0,
                        yaw,
                    );
                }
            }
            Some(Household::Evacuees) => {
                let _ = f.floor(Decor::SuitcaseClosed, rng);
                let _ = f.under_window(G(Gen::PlasterScatter), rng);
            }
            Some(Household::Billet) => {
                let _ = f.floor(Decor::FoldBunk, rng);
            }
            _ => {}
        }
    }
    match kind {
        PropKind::Church => {
            let pews = f.nave();
            f.wall_items(&[S(stock::VASE), G(Gen::Bench)], rng);
            let _ = f.floor(Decor::VotiveCandleStand, rng);
            // Aid station: stretchers laid across the pew seats.
            if let Some(stretcher) = f.has(Decor::StretcherFloor) {
                for &(p, yaw) in pews.iter().skip(1).step_by(3).take(3) {
                    f.on_top(stretcher, p, 19.0, yaw + 90.0);
                }
            }
            let _ = f.floor(Decor::StretcherLeaning, rng);
            f.hang_items(
                &[
                    G(Gen::Crucifix),
                    G(Gen::Picture),
                    G(Gen::Picture),
                    G(Gen::Picture),
                    G(Gen::NoticeBoard),
                ],
                rng,
            );
            for _ in 0..2 {
                let _ = f.under_window(G(Gen::PlasterScatter), rng);
            }
        }
        PropKind::House | PropKind::Farmhouse | PropKind::Cottage if room.upper => {
            let bed = f.against_wall(G(Gen::Bed), rng);
            f.wall_items(&[G(Gen::Wardrobe), G(Gen::Bed), G(Gen::Dresser)], rng);
            let _ = f.against_wall(S(stock::CHAIR_HIBACK), rng);
            // Half-packed suitcase on the bed: the evacuation.
            if matches!(plot.household, None | Some(Household::Evacuees))
                && let (Some((p, yaw)), Some(case)) = (bed, f.has(Decor::SuitcaseOpen))
            {
                f.on_top(case, p + rot(Vec2::new(4.0, -16.0), yaw), 22.0, yaw + 8.0);
            }
            let _ = f.floor(Decor::Washstand, rng);
            if kind == PropKind::Farmhouse {
                let _ = f.floor(Decor::SewingMachineTreadle, rng);
                let _ = f.floor(Decor::Crib, rng);
            }
            if matches!(plot.household, None | Some(Household::Evacuees)) {
                let _ = f.floor(Decor::SuitcaseClosed, rng);
            }
            let rail = if story.military() {
                let _ = f.floor(helmet, rng);
                Decor::CoatPegRailMilitary
            } else {
                Decor::CoatPegRailCivilian
            };
            if let Some(rail) = f.has(rail) {
                let _ = f.on_wall(rail, rng);
            }
            f.hang_items(&[G(Gen::Picture), G(Gen::Crucifix)], rng);
            if let Some(curtain) = f.has(Decor::BlackoutCurtain) {
                let _ = f.beside_window(curtain, rng);
            }
            let c = (room.inner.lo + room.inner.hi) * 0.5;
            f.rug(
                c,
                if room.inner.size().x >= room.inner.size().y {
                    0.0
                } else {
                    90.0
                },
            );
            if sniper {
                let _ = f.under_window(G(Gen::Bedroll), rng);
                let _ = f.under_window(G(Gen::PlasterScatter), rng);
                let _ = f.floor(Decor::AmmoBoxMg, rng);
                let _ = f.floor(helmet, rng);
            }
        }
        PropKind::Cottage => {
            f.dining(story, rng);
            if story == Story::AidPost {
                let _ = f.floor(Decor::StretcherLeaning, rng);
                let _ = f.floor(Decor::StretcherLeaning, rng);
                let _ = f.floor(Decor::StretcherFloor, rng);
                let _ = f.under_window(G(Gen::PlasterScatter), rng);
            } else if plot.household.is_none() {
                let _ = f.floor(Decor::ButterChurn, rng);
                let _ = f.floor(Decor::SpinningWheel, rng);
                let _ = f.floor(Decor::MilkChurn, rng);
            }
            f.wall_items(
                &[
                    G(Gen::Stove),
                    G(Gen::Bed),
                    G(Gen::Dresser),
                    S(stock::BARREL),
                ],
                rng,
            );
            f.hang_items(&[G(Gen::Crucifix), G(Gen::Picture), G(Gen::WallShelf)], rng);
            for d in [Decor::WallClock, Decor::CoatPegRailCivilian] {
                if let Some(fit) = f.has(d) {
                    let _ = f.on_wall(fit, rng);
                }
            }
            if let Some(curtain) = f.has(Decor::BlackoutCurtain) {
                let _ = f.beside_window(curtain, rng);
            }
        }
        PropKind::House | PropKind::Farmhouse => {
            f.dining(story, rng);
            let _ = f.floor(Decor::Armchair, rng);
            if kind == PropKind::Farmhouse && plot.household.is_none() {
                let _ = f.floor(Decor::MilkChurn, rng);
                let _ = f.floor(Decor::MilkChurn, rng);
            }
            match story {
                Story::Hq => {
                    if let Some((p, yaw)) = f.against_wall(G(Gen::Desk), rng) {
                        let lamp = f.has(Decor::OilLampTable).unwrap_or(S(stock::DESK_LAMP));
                        f.on_top(lamp, p + rot(Vec2::new(-16.0, 4.0), yaw), 31.0, yaw);
                        f.on_top(
                            S(stock::BOOKS),
                            p + rot(Vec2::new(8.0, 0.0), yaw),
                            31.0,
                            yaw,
                        );
                    }
                    let _ = f.against_wall(G(Gen::FilingCabinet), rng);
                    let _ = f.floor(Decor::TelephoneSwitchboard, rng);
                    let _ = f.floor(Decor::CableReelSmall, rng);
                    f.hang_items(
                        &[G(Gen::WallMap), G(Gen::WallMap), G(Gen::NoticeBoard)],
                        rng,
                    );
                }
                Story::Billet => {
                    let _ = f.floor(Decor::JerryCan, rng);
                    let _ = f.floor(Decor::AmmoBoxMg, rng);
                    let _ = f.floor(helmet, rng);
                    f.hang_items(&[G(Gen::WallMap)], rng);
                }
                Story::Home | Story::AidPost => {
                    if plot.household.is_none() {
                        let _ = f.floor(Decor::SuitcaseClosed, rng);
                    }
                    f.hang_items(&[G(Gen::WallShelf)], rng);
                }
            }
            if plot.household != Some(Household::Baker) {
                f.wall_items(&[G(Gen::Stove)], rng);
            }
            f.wall_items(
                &[
                    G(Gen::Bookshelf),
                    G(Gen::Dresser),
                    G(Gen::Bench),
                    S(stock::VASE),
                    S(stock::BARREL),
                ],
                rng,
            );
            let military = [Decor::RifleRackWall, Decor::CoatPegRailMilitary];
            let civilian = [Decor::CoatPegRailCivilian, Decor::WallClock];
            let rails = if story.military() { military } else { civilian };
            for d in rails {
                if let Some(fit) = f.has(d) {
                    let _ = f.on_wall(fit, rng);
                }
            }
            if story.military()
                && let Some(clock) = f.has(Decor::WallClock)
            {
                let _ = f.on_wall(clock, rng);
            }
            f.hang_items(&[G(Gen::Picture), G(Gen::Picture), G(Gen::Crucifix)], rng);
            if let Some(curtain) = f.has(Decor::BlackoutCurtain) {
                let _ = f.beside_window(curtain, rng);
                let _ = f.beside_window(curtain, rng);
            }
        }
        PropKind::Barn => {
            for d in [
                Decor::TarpMotorcycle,
                Decor::ShellCrateStack,
                Decor::SackPallet,
                Decor::MilkChurn,
                Decor::MilkChurn,
                Decor::JerryCan,
                Decor::JerryCan,
            ] {
                let _ = f.floor(d, rng);
            }
            f.wall_items(
                &[
                    P(PropKind::Haystack),
                    G(Gen::Workbench),
                    P(PropKind::TimberLogPile),
                    P(PropKind::SupplyCrate),
                    S(stock::BARREL),
                    S(stock::BARREL),
                    P(PropKind::Haystack),
                    S(stock::BASKET),
                ],
                rng,
            );
            f.hang_items(&[G(Gen::WallShelf)], rng);
            if let Some(rail) = f.has(Decor::CoatPegRailCivilian) {
                let _ = f.on_wall(rail, rng);
            }
            if let Some(lamp) = f.has(Decor::OilLampHanging) {
                let _ = f.hang(lamp, None, rng);
            }
        }
        PropKind::Warehouse => {
            for d in [
                Decor::SackPallet,
                Decor::ShellCrateStack,
                Decor::SackPallet,
                Decor::TankSpareParts,
                Decor::PlatformScale,
                Decor::SackTruck,
                Decor::JerryCan,
                Decor::JerryCan,
            ] {
                let _ = f.floor(d, rng);
            }
            f.stove(rng);
            if let Some((p, yaw)) = f.against_wall(G(Gen::Desk), rng) {
                f.on_top(
                    S(stock::BOOKS),
                    p + rot(Vec2::new(6.0, 0.0), yaw),
                    31.0,
                    yaw,
                );
            }
            let _ = f.against_wall(G(Gen::FilingCabinet), rng);
            f.wall_items(
                &[
                    G(Gen::Rack),
                    G(Gen::Rack),
                    P(PropKind::TarpCargoStack),
                    G(Gen::Rack),
                    G(Gen::Workbench),
                    P(PropKind::SupplyCrate),
                    P(PropKind::FuelDrum),
                    P(PropKind::FuelDrum),
                    P(PropKind::SupplyCrate),
                ],
                rng,
            );
            f.hang_items(
                &[
                    G(Gen::SignNoSmoking),
                    G(Gen::SignAmmo),
                    G(Gen::SignIssue),
                    G(Gen::NoticeBoard),
                    G(Gen::WallMap),
                    G(Gen::SignNoSmoking),
                ],
                rng,
            );
            for d in [Decor::ChainHoist, Decor::ChainHoist, Decor::OilLampHanging] {
                if let Some(fit) = f.has(d) {
                    let _ = f.hang(fit, None, rng);
                }
            }
        }
        PropKind::Watermill if !room.upper => {
            for d in [Decor::PlatformScale, Decor::SackPallet] {
                let _ = f.floor(d, rng);
            }
            f.wall_items(
                &[
                    P(PropKind::SupplyCrate),
                    G(Gen::Workbench),
                    S(stock::BASKET),
                    P(PropKind::SupplyCrate),
                    G(Gen::Bench),
                ],
                rng,
            );
            f.hang_items(&[G(Gen::NoticeBoard), G(Gen::WallShelf)], rng);
            for d in [Decor::ChainHoist, Decor::OilLampHanging] {
                if let Some(fit) = f.has(d) {
                    let _ = f.hang(fit, None, rng);
                }
            }
        }
        PropKind::Watermill => {
            // Stone floor over the crossing: engineers have wired the bridge for demolition.
            if let Some((p, yaw)) = f.floor(Decor::ExplosiveCrateStack, rng)
                && let Some(det) = f.has(Decor::DetonatorBox)
            {
                f.on_top(det, p + rot(Vec2::new(-8.0, 0.0), yaw), 30.5, yaw - 15.0);
            }
            for d in [Decor::CableReelSmall, Decor::SpareMillstone] {
                let _ = f.floor(d, rng);
            }
            f.wall_items(&[G(Gen::Rack), P(PropKind::SupplyCrate), G(Gen::Bed)], rng);
            let _ = f.floor(Decor::AmmoBoxMg, rng);
            f.hang_items(&[G(Gen::WallMap)], rng);
            // Observation post over the crossing.
            let _ = f.under_window(G(Gen::Bedroll), rng);
            let _ = f.under_window(G(Gen::PlasterScatter), rng);
        }
        PropKind::Bunker => {
            for d in [
                Decor::FoldBunk,
                Decor::AmmoBoxMg,
                Decor::AmmoBoxMg,
                Decor::HelmetAxis,
            ] {
                let _ = f.floor(d, rng);
            }
            f.stove(rng);
            f.wall_items(
                &[G(Gen::Bench), P(PropKind::SupplyCrate), G(Gen::Table)],
                rng,
            );
            f.hang_items(&[G(Gen::WallMap), G(Gen::SignAmmo)], rng);
        }
        PropKind::HqGarage => {
            for d in [Decor::EngineStand, Decor::JerryCan, Decor::JerryCan] {
                let _ = f.floor(d, rng);
            }
            f.wall_items(&[G(Gen::Workbench), G(Gen::Rack)], rng);
            f.hang_items(&[G(Gen::SignNoSmoking), G(Gen::NoticeBoard)], rng);
        }
        _ => {}
    }
    f.out
}

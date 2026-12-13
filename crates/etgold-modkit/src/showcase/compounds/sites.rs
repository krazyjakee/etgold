use glam::Vec2;

use super::super::props::PropKind;
use super::super::stock;
use super::super::terrain::{Household, Plot, watermill_site};
use super::planner::{Edge, Face, Frame, Line, Plan};
use super::{Gen, Item, WallStyle};

/// Watermill hero building of Millford west (local `+X` is the wheel / river side).
fn mill_kind() -> PropKind {
    PropKind::Watermill
}

const LOW_STONE: Line = Line::Wall {
    height: 60.0,
    style: WallStyle::Fieldstone,
    thick: 22.0,
};
const GARDEN: Line = Line::Wall {
    height: 104.0,
    style: WallStyle::Fieldstone,
    thick: 24.0,
};
const ESTATE: Line = Line::Wall {
    height: 132.0,
    style: WallStyle::Fieldstone,
    thick: 28.0,
};
const CHURCHYARD: Line = Line::Wall {
    height: 60.0,
    style: WallStyle::Churchyard,
    thick: 22.0,
};
const TOWN: Line = Line::Wall {
    height: 112.0,
    style: WallStyle::Plaster,
    thick: 24.0,
};
const CONCRETE: Line = Line::Wall {
    height: 120.0,
    style: WallStyle::Concrete,
    thick: 24.0,
};
const PARAPET: Line = Line::Wall {
    height: 64.0,
    style: WallStyle::Concrete,
    thick: 28.0,
};

fn farm_palette() -> Vec<Item> {
    vec![
        Item::Gen(Gen::Cart),
        Item::Prop(PropKind::Haystack),
        Item::Prop(PropKind::TimberLogPile),
        Item::Prop(PropKind::SupplyCrate),
        Item::Gen(Gen::Trough),
        Item::Prop(PropKind::StoneWallRuined),
        Item::Stock(stock::SANDBAGS),
    ]
}

fn town_palette() -> Vec<Item> {
    vec![
        Item::Prop(PropKind::SupplyCrate),
        Item::Stock(stock::SANDBAGS),
        Item::Gen(Gen::Rubble),
        Item::Gen(Gen::Cart),
        Item::Prop(PropKind::StoneWallRuined),
        Item::Prop(PropKind::TarpCargoStack),
    ]
}

fn military_palette() -> Vec<Item> {
    vec![
        Item::Stock(stock::SANDBAGS),
        Item::Prop(PropKind::SupplyCrate),
        Item::Prop(PropKind::TarpCargoStack),
        Item::Gen(Gen::Rubble),
        Item::Stock(stock::SPOOL),
        Item::Prop(PropKind::FuelDrum),
        Item::Prop(PropKind::FieldGenerator),
    ]
}

/// Westbrook: church-square town. The capture point is the walled churchyard north of the
/// square; houses line the square and the street, gardens and barns behind garden walls.
pub(super) fn westbrook(p: &mut Plan<'_>) {
    p.capture = p.f.at(0.0, 430.0);
    use Face::{E, N, S, W};
    use PropKind::{Barn, Church, Cottage, Farmhouse, House};
    p.building(Church, -40.0, 760.0, S);
    p.dwelling(House, -960.0, 440.0, S, Household::Baker);
    p.dwelling(Cottage, 940.0, 430.0, S, Household::AidPost);
    p.building(Barn, -1_030.0, 1_010.0, E);
    p.dwelling(Farmhouse, 1_010.0, 980.0, W, Household::Dairy);
    // South side of the square (the lane leaves south-east between them).
    p.dwelling(House, -860.0, -440.0, N, Household::Evacuees);
    p.dwelling(Cottage, -340.0, -420.0, N, Household::Tailor);
    p.dwelling(House, 760.0, -440.0, N, Household::Billet);
    p.dwelling(Farmhouse, 1_180.0, -470.0, N, Household::Office);
    p.dwelling(Cottage, -1_120.0, -950.0, E, Household::Weaver);

    // Churchyard: waist-high church-stone wall, square gate + three lychgates.
    p.ring(
        0.0,
        600.0,
        640.0,
        400.0,
        [CHURCHYARD; 4],
        &[
            (Edge::S, 0.5, 300.0),
            (Edge::S, 0.1, 104.0),
            (Edge::E, 0.45, 112.0),
            (Edge::W, 0.6, 112.0),
            (Edge::N, 0.85, 104.0),
        ],
    );
    // Graves and tombs (west), well and cart (east), a sandbagged gate post.
    for (a, s) in [(-470.0, 300.0), (-470.0, 450.0), (-320.0, 300.0)] {
        p.model(Gen::Tomb, a, s, 0.0);
    }
    for k in 0..5 {
        p.model(Gen::Headstone, -580.0 + k as f32 * 48.0, 380.0, 0.0);
        p.model(Gen::Headstone, -560.0 + k as f32 * 48.0, 520.0, 0.0);
    }
    p.model(Gen::Well, 300.0, 360.0, 0.0);
    p.model(Gen::Cart, 470.0, 290.0, 20.0);
    p.crates(160.0, 480.0, 10.0, 2);
    p.model(Gen::Rubble, 540.0, 470.0, 35.0);
    p.prop(PropKind::StoneWallRuined, -130.0, 470.0, 0.0);
    p.sandbag_nest(-180.0, 270.0, -90.0);
    // Square (south verge) and the street.
    p.model(Gen::Trough, -560.0, -250.0, 0.0);
    p.model(Gen::Stall, 380.0, -260.0, 0.0);
    p.model(Gen::Cart, -100.0, -270.0, -8.0);
    p.crates(150.0, -250.0, 0.0, 2);
    // Town perimeter: garden walls with alleys; the roads open vehicle gates.
    p.ring(
        0.0,
        150.0,
        1_480.0,
        1_250.0,
        [GARDEN; 4],
        &[
            (Edge::S, 0.3, 128.0),
            (Edge::E, 0.7, 128.0),
            (Edge::N, 0.5, 128.0),
            (Edge::W, 0.35, 128.0),
        ],
    );
    // Back gardens behind the south row.
    p.line(
        -1_380.0,
        -720.0,
        -160.0,
        -720.0,
        Line::Fence,
        &[(0.5, 120.0)],
    );
    p.prop(PropKind::Haystack, -700.0, -900.0, 10.0);
    p.prop(PropKind::TimberLogPile, 300.0, -800.0, 0.0);
    p.model(Gen::Cart, 800.0, -880.0, 70.0);
    p.prop(PropKind::Haystack, -1_200.0, 640.0, 0.0);
    p.prop(PropKind::TimberLogPile, 1_250.0, 560.0, 90.0);
    p.fill_cover(19, &town_palette());
}

/// Kesselfeld: walled manor farm estate around a courtyard south of the road.
pub(super) fn kesselfeld(p: &mut Plan<'_>) {
    p.capture = p.f.at(0.0, -520.0);
    use Face::{E, N, S, W};
    use PropKind::{Barn, Cottage, Farmhouse, Warehouse};
    p.dwelling(Farmhouse, 0.0, -1_080.0, N, Household::Office);
    p.building(Barn, -470.0, -740.0, E);
    p.building(Cottage, 500.0, -650.0, W);
    p.building(Warehouse, -640.0, 520.0, S);
    p.building(Cottage, 680.0, 430.0, S);
    p.building(Barn, -1_150.0, -1_000.0, E);
    p.building(Cottage, 1_120.0, -900.0, W);
    // Estate wall: tall rubble stone, main gate on the road, three wicket gates.
    p.ring(
        0.0,
        -780.0,
        720.0,
        480.0,
        [ESTATE; 4],
        &[
            (Edge::N, 0.5, 300.0),
            (Edge::E, 0.5, 112.0),
            (Edge::W, 0.4, 112.0),
            (Edge::S, 0.3, 112.0),
        ],
    );
    // Courtyard: well, hay cart, trough, haystack, crates, log pile, a sandbagged gate.
    p.model(Gen::Well, 40.0, -640.0, 0.0);
    p.model(Gen::Cart, -130.0, -460.0, 30.0);
    p.model(Gen::Trough, 190.0, -780.0, 90.0);
    p.prop(PropKind::Haystack, -150.0, -780.0, 0.0);
    p.crates(230.0, -460.0, 0.0, 2);
    p.prop(PropKind::TimberLogPile, -170.0, -620.0, 90.0);
    p.model(Gen::Rubble, 260.0, -600.0, 15.0);
    p.sandbag_nest(240.0, -360.0, 90.0);
    // Field walls / palisade around the outer yards and paddocks.
    p.ring(
        0.0,
        -300.0,
        1_420.0,
        1_250.0,
        [LOW_STONE, Line::Palisade, Line::Palisade, LOW_STONE],
        &[
            (Edge::S, 0.6, 140.0),
            (Edge::E, 0.3, 140.0),
            (Edge::N, 0.25, 140.0),
            (Edge::W, 0.7, 140.0),
        ],
    );
    p.prop(PropKind::Haystack, 1_000.0, -1_350.0, 20.0);
    p.prop(PropKind::TimberLogPile, -980.0, 300.0, 0.0);
    p.model(Gen::Cart, 900.0, 250.0, -30.0);
    p.fill_cover(19, &farm_palette());
}

/// Hollow Farm: farmstead in a hollow, barns in a U around the yard north of the road.
pub(super) fn hollow_farm(p: &mut Plan<'_>) {
    p.capture = p.f.at(0.0, 440.0);
    use Face::{E, N, S, W};
    use PropKind::{Barn, Cottage, Farmhouse, House};
    p.building(Barn, -560.0, 560.0, E);
    p.building(Barn, 560.0, 560.0, W);
    p.dwelling(Farmhouse, 0.0, 1_000.0, S, Household::Dairy);
    p.building(Cottage, -420.0, -430.0, N);
    p.building(House, 760.0, -440.0, N);
    p.building(Cottage, 1_150.0, 960.0, W);
    // Low drystone wall on the road side, palisade round the back of the steading.
    p.ring(
        0.0,
        760.0,
        840.0,
        540.0,
        [LOW_STONE, Line::Hedge, Line::Hedge, Line::Hedge],
        &[
            (Edge::S, 0.5, 300.0),
            (Edge::E, 0.5, 120.0),
            (Edge::N, 0.75, 120.0),
            (Edge::W, 0.3, 120.0),
        ],
    );
    p.prop(PropKind::Haystack, -170.0, 660.0, 10.0);
    p.prop(PropKind::Haystack, 190.0, 300.0, 40.0);
    p.model(Gen::Cart, -160.0, 330.0, -20.0);
    p.model(Gen::Trough, 160.0, 660.0, 0.0);
    p.prop(PropKind::TimberLogPile, 220.0, 520.0, 90.0);
    p.crates(-220.0, 490.0, 0.0, 1);
    p.model(Gen::Rubble, 20.0, 760.0, 60.0);
    p.prop(PropKind::StoneWallRuined, -40.0, 560.0, 0.0);
    // Paddock fences and a hay barn yard outside.
    p.line(
        -1_400.0,
        1_400.0,
        1_400.0,
        1_400.0,
        Line::Hedge,
        &[(0.3, 160.0), (0.7, 160.0)],
    );
    p.line(
        -1_300.0,
        200.0,
        -1_300.0,
        1_300.0,
        Line::Hedge,
        &[(0.5, 160.0)],
    );
    p.prop(PropKind::Haystack, -1_000.0, 1_150.0, 0.0);
    p.prop(PropKind::Haystack, 900.0, 1_250.0, 30.0);
    p.prop(PropKind::TimberLogPile, -950.0, -700.0, 0.0);
    p.fill_cover(19, &farm_palette());
}

/// Eastvale: market village. The market square opens off the main street (south side) with a
/// market street leaving it to the south; the lane leaves the street northward.
pub(super) fn eastvale(p: &mut Plan<'_>) {
    p.capture = p.f.at(0.0, -480.0);
    use Face::{E, N, S, W};
    use PropKind::{Barn, Cottage, Farmhouse, House, Warehouse};
    p.building(House, -780.0, -460.0, E);
    p.building(Cottage, -770.0, -960.0, E);
    p.building(House, 780.0, -460.0, W);
    p.building(House, 780.0, -990.0, W);
    p.building(Cottage, -330.0, -1_150.0, N);
    p.building(Farmhouse, 390.0, -1_170.0, N);
    // North side of the street.
    p.building(House, -680.0, 430.0, S);
    p.building(Cottage, 400.0, 420.0, S);
    p.building(House, 1_000.0, 430.0, S);
    p.building(Warehouse, -1_100.0, 1_000.0, S);
    p.building(Barn, 1_150.0, -1_200.0, W);
    // Market square: low rendered wall along the street with two openings, market street south.
    p.ring(
        0.0,
        -580.0,
        560.0,
        380.0,
        [
            Line::Wall {
                height: 52.0,
                style: WallStyle::Plaster,
                thick: 20.0,
            },
            TOWN,
            Line::Wall {
                height: 52.0,
                style: WallStyle::Plaster,
                thick: 20.0,
            },
            TOWN,
        ],
        &[
            (Edge::N, 0.22, 220.0),
            (Edge::N, 0.78, 220.0),
            (Edge::S, 0.5, 170.0),
        ],
    );
    for (a, s, yaw) in [
        (-300.0, -410.0, 0.0),
        (300.0, -410.0, 0.0),
        (-300.0, -760.0, 180.0),
        (300.0, -760.0, 180.0),
    ] {
        p.model(Gen::Stall, a, s, yaw);
    }
    p.model(Gen::Well, 0.0, -600.0, 0.0);
    p.model(Gen::Cart, -130.0, -840.0, 90.0);
    p.crates(170.0, -320.0, 0.0, 2);
    p.crates(-460.0, -620.0, 90.0, 3);
    p.prop(PropKind::TarpCargoStack, 460.0, -600.0, 90.0);
    p.sandbag_nest(0.0, -300.0, 90.0);
    // Town wall.
    p.ring(
        0.0,
        -250.0,
        1_460.0,
        1_250.0,
        [TOWN; 4],
        &[
            (Edge::S, 0.5, 140.0),
            (Edge::E, 0.3, 128.0),
            (Edge::N, 0.7, 128.0),
            (Edge::W, 0.6, 128.0),
        ],
    );
    p.model(Gen::Rubble, -300.0, 700.0, 10.0);
    p.prop(PropKind::TimberLogPile, 700.0, 800.0, 0.0);
    p.model(Gen::Cart, -1_100.0, -500.0, 60.0);
    p.fill_cover(19, &town_palette());
}

/// Millford west: mill town around the watermill yard north of the highway.
pub(super) fn millford_w(p: &mut Plan<'_>) {
    // Frame on the watermill (quay on the west bank): `u` = the mill's local +X (wheel,
    // towards the river), `v` = its local +Y (back). The mill yard opens in front of its door
    // (-v) and the town runs back from the yard down to the highway.
    let (mill_c, mill_yaw) = watermill_site();
    let u = Vec2::from_angle(mill_yaw);
    p.f = Frame {
        o: mill_c,
        u,
        v: u.perp(),
    };
    p.plots.push(Plot {
        household: None,
        kind: mill_kind(),
        center: mill_c,
        yaw_deg: mill_yaw.to_degrees(),
        z: 0.0,
        cluster: p.cluster,
    });
    p.capture = p.f.at(-700.0, -660.0);
    use Face::{E, N, S};
    use PropKind::{Barn, Cottage, House, Warehouse};
    // Granary and miller's cottage close the yard to the west, a barn behind the mill.
    p.building(Warehouse, -1300.0, -560.0, E);
    p.building(Cottage, -1100.0, 160.0, S);
    p.building(Barn, -1790.0, 250.0, E);
    // Town between the yard and the highway.
    p.building(House, -1300.0, -1_380.0, N);
    p.building(House, -720.0, -1_400.0, N);
    p.building(Cottage, -210.0, -1_380.0, N);
    p.building(House, -1890.0, -1_050.0, E);
    p.ring(
        -740.0,
        -620.0,
        560.0,
        400.0,
        [GARDEN; 4],
        &[
            (Edge::S, 0.5, 300.0),
            (Edge::W, 0.6, 112.0),
            (Edge::E, 0.4, 112.0),
        ],
    );
    // Mill yard: sacks and crates waiting for the mill, a cart, timber and a trough.
    p.model(Gen::Cart, -800.0, -560.0, 15.0);
    p.crates(-1020.0, -760.0, 0.0, 2);
    p.prop(PropKind::TarpCargoStack, -500.0, -820.0, 0.0);
    p.model(Gen::Rubble, -1060.0, -420.0, 50.0);
    p.prop(PropKind::TimberLogPile, -480.0, -480.0, 0.0);
    p.model(Gen::Trough, -660.0, -380.0, 0.0);
    p.crates(-870.0, -880.0, 20.0, 1);
    p.model(Gen::Well, -740.0, -760.0, 0.0);
    p.sandbag_nest(-740.0, -960.0, -90.0);
    p.ring(
        -940.0,
        -650.0,
        1_100.0,
        1_050.0,
        [TOWN; 4],
        &[
            (Edge::S, 0.5, 128.0),
            (Edge::N, 0.4, 128.0),
            (Edge::W, 0.3, 128.0),
            (Edge::W, 0.75, 128.0),
        ],
    );
    p.model(Gen::Stall, -1040.0, -1_150.0, 0.0);
    p.prop(PropKind::Haystack, -1540.0, 0.0, 0.0);
    p.fill_cover(19, &town_palette());
}

/// Millford east: bridgehead customs and warehouse yard south of the highway.
pub(super) fn millford_e(p: &mut Plan<'_>) {
    p.capture = p.f.at(300.0, -560.0);
    use Face::{N, S, W};
    use PropKind::{Cottage, House, Warehouse};
    p.building(Warehouse, 300.0, -1_100.0, N);
    p.building(House, 780.0, -640.0, W);
    p.building(House, 700.0, 440.0, S);
    p.building(Cottage, 1_200.0, 430.0, S);
    p.building(Warehouse, 1_350.0, -900.0, W);
    // Customs yard: concrete wall, barrier gate on the highway, side and rear gates.
    p.ring(
        300.0,
        -820.0,
        640.0,
        480.0,
        [CONCRETE; 4],
        &[
            (Edge::N, 0.45, 320.0),
            (Edge::E, 0.5, 112.0),
            (Edge::W, 0.4, 112.0),
            (Edge::S, 0.7, 112.0),
        ],
    );
    p.prop(PropKind::TarpCargoStack, 60.0, -680.0, 0.0);
    p.prop(PropKind::TarpCargoStack, 460.0, -450.0, 90.0);
    p.prop(PropKind::TarpCargoStack, -180.0, -840.0, 90.0);
    p.crates(150.0, -450.0, 0.0, 2);
    p.crates(-160.0, -600.0, 15.0, 3);
    p.crates(320.0, -740.0, 0.0, 2);
    p.drums(500.0, -760.0, 4);
    p.put(Item::Stock(stock::TRUCK_WRECK), -120.0, -740.0, 80.0, 1);
    p.sandbag_nest(130.0, -380.0, 90.0);
    p.put(Item::Stock(stock::SPOOL), -250.0, -420.0, 0.0, 1);
    // Bridgehead approach: dragon's teeth and a palisade screen toward the river.
    for k in 0..4 {
        p.put(
            Item::Stock(stock::DRAGON_TEETH),
            -420.0,
            -360.0 - k as f32 * 120.0,
            90.0,
            1,
        );
    }
    p.line(
        -700.0,
        300.0,
        -700.0,
        1_100.0,
        Line::Palisade,
        &[(0.5, 140.0)],
    );
    p.line(
        -700.0,
        -300.0,
        -700.0,
        -1_300.0,
        Line::Palisade,
        &[(0.5, 140.0)],
    );
    p.fill_cover(19, &military_palette());
}

/// Rail Depot: engine shed and platform yard (world axes; the yard is the capture zone).
pub(super) fn rail_depot(p: &mut Plan<'_>) {
    use PropKind::{Bunker, CamoNetCanopy, RadioMast, Warehouse, Watchtower};
    for (dx, dy, kind, yaw) in [
        (-860.0, -520.0, Warehouse, 90.0),
        (-860.0, 460.0, Warehouse, 90.0),
        // Engine shed at the head of the sidings, facing the yard.
        (310.0, 1_420.0, Warehouse, 180.0),
        (-1_440.0, -30.0, Bunker, 90.0),
        (-1_360.0, -860.0, Watchtower, 0.0),
        (1_160.0, 840.0, Watchtower, 0.0),
        (-1_340.0, 380.0, RadioMast, 0.0),
        (-240.0, -960.0, CamoNetCanopy, 90.0),
    ] {
        p.fixed(kind, dx, dy, yaw);
    }
    // Yard walls (the timber palisade along the sidings is depot dressing).
    p.line(
        -1_560.0,
        -1_250.0,
        -1_560.0,
        1_200.0,
        CONCRETE,
        &[(0.75, 120.0)],
    );
    p.line(
        -1_560.0,
        -1_250.0,
        400.0,
        -1_250.0,
        CONCRETE,
        &[(0.55, 300.0), (0.85, 112.0)],
    );
    p.line(
        400.0,
        1_220.0,
        -1_560.0,
        1_220.0,
        CONCRETE,
        &[(0.85, 120.0)],
    );
    // Concrete blast walls and freight across the yard.
    p.low_wall(-420.0, -260.0, 200.0, 90.0, 72.0, WallStyle::Concrete);
    p.low_wall(-120.0, 380.0, 220.0, 0.0, 72.0, WallStyle::Concrete);
    p.low_wall(100.0, -420.0, 180.0, 0.0, 72.0, WallStyle::Concrete);
    p.crates(-320.0, 220.0, 0.0, 2);
    p.crates(-200.0, -340.0, 10.0, 3);
    p.put(Item::Stock(stock::SPOOL), 80.0, 300.0, 0.0, 1);
    p.put(Item::Stock(stock::SPOOL), -460.0, 40.0, 90.0, 1);
    p.put(Item::Stock(stock::TRUCK_WRECK), -560.0, 560.0, -10.0, 1);
    p.model(Gen::Rubble, 40.0, -560.0, 20.0);
    p.drums(-120.0, 120.0, 3);
    p.sandbag_nest(-380.0, -620.0, -90.0);
    p.model(Gen::Workbench, -560.0, -160.0, 90.0);
    p.prop(PropKind::FieldGenerator, -520.0, -280.0, 90.0);
    p.fill_cover(19, &military_palette());
}

/// Radar Hill: bunker complex ringed around the dish (300u around the centre stay clear).
pub(super) fn radar_hill(p: &mut Plan<'_>) {
    use PropKind::{Bunker, CamoNetCanopy, RadioMast, Sandbags, Watchtower};
    for (dx, dy, kind, yaw) in [
        (-420.0, -180.0, Bunker, 15.0),
        (420.0, -210.0, Bunker, -20.0),
        (-140.0, 640.0, Bunker, 180.0),
        (-680.0, 220.0, Watchtower, 0.0),
        (680.0, 200.0, Watchtower, 0.0),
        (300.0, 330.0, RadioMast, 0.0),
        (-560.0, 440.0, CamoNetCanopy, -35.0),
        (590.0, -20.0, CamoNetCanopy, 180.0),
        (-160.0, -640.0, Sandbags, 0.0),
        (160.0, -640.0, Sandbags, 0.0),
        (-660.0, -260.0, Sandbags, 90.0),
        (660.0, -260.0, Sandbags, 90.0),
    ] {
        p.fixed(kind, dx, dy, yaw);
    }
    // Revetments around the dish (r 330..430), leaving the inner 300u clear.
    for k in 0..6 {
        let ang = 30.0 + k as f32 * 60.0;
        let d = Vec2::from_angle(f32::to_radians(ang)) * 380.0;
        p.low_wall(d.x, d.y, 180.0, ang + 90.0, 88.0, WallStyle::Concrete);
    }
    // Outer parapet ring with the track gate and three footpath gaps.
    let r = 760.0;
    let n = 16;
    for k in 0..n {
        let a0 = f32::to_radians(k as f32 * 360.0 / n as f32 + 11.25);
        let a1 = f32::to_radians((k + 1) as f32 * 360.0 / n as f32 + 11.25);
        // Footpath gaps (S, W, E-south-east).
        if matches!(k, 3 | 7 | 15) {
            continue;
        }
        let (q0, q1) = (Vec2::from_angle(a0) * r, Vec2::from_angle(a1) * r);
        p.line(q0.x, q0.y, q1.x, q1.y, PARAPET, &[]);
    }
    p.crates(-260.0, -440.0, 15.0, 2);
    p.crates(260.0, 460.0, -10.0, 1);
    p.drums(320.0, -460.0, 3);
    p.model(Gen::Rubble, -520.0, -460.0, 30.0);
    p.model(Gen::Rubble, 520.0, 480.0, 70.0);
    p.prop(PropKind::TarpCargoStack, -380.0, 300.0, 60.0);
    p.prop(PropKind::FieldGenerator, 200.0, 360.0, -30.0);
    p.fill_cover(19, &military_palette());
}

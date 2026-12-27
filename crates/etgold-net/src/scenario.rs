//! Native-only, bounded public scenario state. No Protocol 84 netfield changes.
use glam::{Vec2, Vec3};
use std::fmt::Write;

pub const SLOT: u16 = 922;
pub const MAX_BYTES: usize = 960;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub elapsed: i32,
    pub rate: u8,
    pub contested: bool,
}

#[derive(Clone, Debug)]
pub struct Scene {
    pub digest: Option<u32>,
    pub holds: Vec<Progress>,
    pub escort: Option<EscortState>,
}

impl Scene {
    /// Keep the original record for v1 packs and their demo readers.
    pub fn legacy_escort(body: &str, index: usize) -> Option<String> {
        if body.is_empty() || body.len() > MAX_BYTES {
            return None;
        }
        let dest = match index {
            0 => "station",
            1 => "siding",
            _ => "bridgehead",
        };
        let record = body
            .replace(" reverse", &format!(" {dest}"))
            .replace(&format!(" cp={index}"), &format!(" checkpoint={dest}"));
        let value = format!("norddal {record}");
        (value.len() <= MAX_BYTES).then_some(value)
    }

    pub fn encode(digest: u32, holds: &[Progress], body: &str) -> Option<String> {
        if holds.len() > 12 || body.len() > MAX_BYTES {
            return None;
        }
        let mut out = format!("sc1 {digest:08x} {}", holds.len());
        for h in holds {
            write!(out, " {}:{}:{}", h.elapsed, h.rate, u8::from(h.contested)).ok()?;
        }
        if !body.is_empty() {
            out.push(' ');
            out.push_str(body);
        }
        (out.len() <= MAX_BYTES).then_some(out)
    }

    pub fn decode(value: &str, local: i32) -> Option<Self> {
        if value.len() > MAX_BYTES || !value.is_ascii() {
            return None;
        }
        if let Some(body) = value.strip_prefix("norddal ") {
            let escort = EscortState::read(body, local);
            if escort.is_none() {
                // Early demos only carried the four scene fields.
                let fields = body.split_ascii_whitespace();
                if fields.clone().count() != 4
                    || !fields.into_iter().all(|s| s.parse::<i32>().is_ok())
                {
                    return None;
                }
            }
            return Some(Self {
                digest: None,
                holds: vec![],
                escort,
            });
        }
        let mut fields = value.strip_prefix("sc1 ")?.split_ascii_whitespace();
        let digest = u32::from_str_radix(fields.next()?, 16).ok()?;
        let count = fields.next()?.parse::<usize>().ok()?;
        if count > 12 {
            return None;
        }
        let mut holds = Vec::with_capacity(count);
        for _ in 0..count {
            let mut h = fields.next()?.split(':');
            let elapsed = h.next()?.parse::<i32>().ok()?;
            let rate = h.next()?.parse::<u8>().ok()?;
            let contested = match h.next()? {
                "1" => true,
                "0" => false,
                _ => return None,
            };
            if !(0..=3600000).contains(&elapsed) || rate > 128 || h.next().is_some() {
                return None;
            }
            holds.push(Progress {
                elapsed,
                rate,
                contested,
            });
        }
        let body = fields.collect::<Vec<_>>().join(" ");
        let escort = if body.is_empty() {
            None
        } else {
            Some(EscortState::read(&body, local)?)
        };
        Some(Self {
            digest: Some(digest),
            holds,
            escort,
        })
    }
}

#[derive(Clone, Debug)]
pub struct EscortState {
    pub storm_end: i32,
    pub pickup: Option<Vec3>,
    pub checkpoint_index: usize,
    pub reversing: bool,
    pub station: i32,
    pub storm: bool,
    pub checkpoint_known: bool,
    pub at_limit: bool,
    pub tunnel: bool,
    pub camp_open: bool,
    pub coasting: bool,
    pub coach_contested: bool,
    pub rider: bool,
    pub winner: Option<bool>,
    pub hall_speed: i32,
    pub order: i32,
    pub train: Vec2,
    pub moving: bool,
    pub board: bool,
    pub phase: &'static str,
    pub relay: bool,
    pub relay_closed: bool,
    pub connected: bool,
    pub signal_due: Option<i32>,
    pub local_courier: Option<bool>,
    pub dropped: Option<Vec3>,
    pub return_at: i32,
    pub countdown: i32,
    pub slide: i32,
    pub fire: bool,
    pub hall_contested: bool,
    pub hut_contested: bool,
    pub camp_contested: bool,
}

fn position(fields: &mut std::str::SplitAsciiWhitespace<'_>) -> Option<Vec2> {
    let mut coord = || {
        let value = fields.next()?.parse::<i32>().ok()?;
        (-65536..=65536).contains(&value).then_some(value as f32)
    };
    Some(Vec2::new(coord()?, coord()?))
}

impl EscortState {
    fn read(scene: &str, local_client: i32) -> Option<Self> {
        let (prefix, hud) = scene.split_once(" hud ")?;
        let mut fields = prefix.split_ascii_whitespace();
        let storm_end = fields.next()?.parse().ok()?;
        let storm = storm_end > 0;
        let fire = match fields.next()? {
            "1" => true,
            "0" => false,
            _ => return None,
        };
        let slide = fields.next()?.parse().ok()?;
        let countdown = fields.next()?.parse().ok()?;
        let mut hud = hud.split_ascii_whitespace();
        let station = hud.next()?.parse::<i32>().ok()?;
        let order = hud.next()?.parse::<i32>().ok()?;
        if !(0..=3600).contains(&station)
            || !(0..=3600).contains(&order)
            || storm_end < 0
            || slide < -1
            || countdown < 0
        {
            return None;
        }
        let train = position(&mut hud)?;
        let phase = match hud.next()? {
            "waiting" => "waiting",
            "carried" => "carried",
            "ready" => "ready",
            "signalling" => "signalling",
            "delivered" => "delivered",
            "dropped" => "dropped",
            _ => return None,
        };
        let moving = match hud.next()? {
            "1" => true,
            "0" => false,
            _ => return None,
        };
        let return_at = hud.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        let mut board = false;
        let mut local_courier = None;
        let mut relay = false;
        let mut relay_closed = false;
        let mut connected = false;
        let mut signal_due = None;
        let mut hall_contested = false;
        let mut hall_speed = 1;
        let mut hut_contested = false;
        let mut camp_contested = false;
        let mut checkpoint_known = false;
        let mut checkpoint_index = 0;
        let mut reversing = false;
        let mut at_limit = false;
        let mut tunnel = false;
        let mut camp_open = false;
        let mut coasting = false;
        let mut coach_contested = false;
        let mut rider = false;
        let mut winner = None;
        for hint in hud {
            match hint {
                "checkpoint=station" | "checkpoint=siding" | "checkpoint=bridgehead" => {
                    checkpoint_known = true;
                    checkpoint_index = match hint {
                        "checkpoint=siding" => 1,
                        "checkpoint=bridgehead" => 2,
                        _ => 0,
                    };
                }
                "limit" => at_limit = true,
                "tunnel" => tunnel = true,
                "camp-open" => camp_open = true,
                "coasting" => coasting = true,
                "coach-contested" => coach_contested = true,
                "rider" => rider = true,
                "train-win" => winner = Some(true),
                "bridge-win" => winner = Some(false),
                "relay" => relay = true,
                "relay-closed" => relay_closed = true,
                "connected" => connected = true,
                "hall-contested" => hall_contested = true,
                "hut-contested" => hut_contested = true,
                "camp-contested" => camp_contested = true,
                "board" => board = true,
                "station" | "siding" | "bridgehead" => {
                    reversing = true;
                    checkpoint_index = match hint {
                        "siding" => 1,
                        "bridgehead" => 2,
                        _ => 0,
                    };
                }
                "reverse" => reversing = true,
                v if v.starts_with("cp=") => {
                    checkpoint_index = v[3..].parse::<usize>().ok()?;
                    if checkpoint_index > 16 {
                        return None;
                    }
                    checkpoint_known = true;
                }
                _ => {
                    if let Some(speed) = hint.strip_prefix("hall-speed=") {
                        hall_speed = speed.parse::<i32>().unwrap_or(1).clamp(1, 128);
                    } else if let Some(at) = hint.strip_prefix("signal=") {
                        signal_due = at.parse::<i32>().ok().filter(|&at| at > 0);
                    } else if let Some(id) = hint.strip_prefix("courier=")
                        && let Ok(id) = id.parse::<i32>()
                        && id >= 0
                    {
                        local_courier = Some(id == local_client);
                    }
                }
            }
        }
        // The retired relay has no pending actions, package or deadlines.
        if relay_closed
            && (relay
                || connected
                || phase != "waiting"
                || order != 0
                || return_at != 0
                || countdown != 0
                || signal_due.is_some()
                || local_courier.is_some())
        {
            return None;
        }
        let pickup = match phase {
            "dropped" | "ready" if fields.clone().next().is_some() => {
                let xy = position(&mut fields)?;
                let z = fields.next()?.parse::<i32>().ok()?;
                if !(-65536..=65536).contains(&z) {
                    return None;
                }
                Some(xy.extend(z as f32))
            }
            "waiting" | "signalling" | "ready" | "carried" | "delivered" => None,
            _ => return None,
        };
        if fields.next().is_some() {
            return None;
        }
        Some(Self {
            storm_end,
            pickup,
            checkpoint_index,
            reversing,
            station,
            storm,
            checkpoint_known,
            at_limit,
            tunnel,
            camp_open,
            coasting,
            coach_contested,
            rider,
            winner,
            hall_speed,
            order,
            train,
            moving,
            board,
            phase,
            relay,
            relay_closed,
            connected,
            signal_due,
            local_courier,
            dropped: pickup.filter(|_| phase == "dropped"),
            return_at,
            countdown,
            slide,
            fire,
            hall_contested,
            hut_contested,
            camp_contested,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_relay_cannot_carry_live_orders_or_a_countdown() {
        let wire = "sc1 1234 0 0 0 0 0 hud 15 0 -3648 0 waiting 1 0 relay-closed cp=2";
        let escort = Scene::decode(wire, 3).unwrap().escort.unwrap();
        assert!(escort.relay_closed && !escort.relay);
        for hint in ["relay", "connected", "signal=100", "courier=3"] {
            assert!(Scene::decode(&format!("{wire} {hint}"), 3).is_none());
        }
        assert!(Scene::decode(&wire.replace("0 hud", "35000 hud"), 3).is_none());
    }

    #[test]
    fn public_record_has_bounded_progress_and_numeric_checkpoints() {
        let progress = Progress {
            elapsed: 42000,
            rate: 3,
            contested: false,
        };
        let body = "0 0 0 0 hud 0 0 6 -3 waiting 1 0 reverse cp=8";
        let wire = Scene::encode(0x1234, &[progress], body).unwrap();
        let decoded = Scene::decode(&wire, 3).unwrap();
        assert_eq!(decoded.digest, Some(0x1234));
        assert_eq!(decoded.holds, [progress]);
        let escort = decoded.escort.unwrap();
        assert!(escort.reversing);
        assert_eq!(escort.checkpoint_index, 8);
        assert!(Scene::encode(1, &[progress; 13], "").is_none());
        assert!(Scene::decode(&wire.replace("cp=8", "cp=17"), 0).is_none());
        assert!(Scene::decode("sc1 0 1 0:255:0", 0).is_none());
        assert!(Scene::decode(&" ".repeat(MAX_BYTES + 1), 0).is_none());
    }
}

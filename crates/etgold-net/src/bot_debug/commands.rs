//! Client-to-server bot debug requests (`botdebug ...`) and console draw-layer command parsing.

use serde::{Deserialize, Serialize};

use super::{
    BOT_DEBUG_CLIENT_CMD, BotDebugLayers, BotDebugWireError, DEFAULT_DEBUG_INSPECT_RADIUS,
    MAX_DEBUG_INSPECT_RADIUS, MAX_DEBUG_TEXT_LEN, MIN_DEBUG_INSPECT_RADIUS,
};

/// Interactive goal/route authoring command sent by an authorized ETGold admin client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BotGoalAuthorAction {
    /// Create a new MapGoal at the admin's camera position and aim direction.
    AddGoal {
        /// Goal archetype token (`camp`, `defend`, `attack`, `snipe`, `mobilemg42`, `airstrike`,
        /// `plantmine`, `smokebomb`).
        kind: String,
        /// Goal identifier (sanitized ASCII token, no whitespace).
        name: String,
        /// Occupation/interaction radius in Quake units.
        radius: f32,
    },
    /// Enable or disable an existing MapGoal by name.
    ToggleGoal { name: String, enable: bool },
    /// Update the base priority (`0.0..=2.0`) of an existing MapGoal by name.
    SetPriority { name: String, priority: f32 },
    /// Place a new `ROUTE` flanking waypoint node at the admin's camera position.
    AddRouteNode { name: String },
    /// Link a goal pattern or parent route node to a target route node with `weight`.
    LinkRoute {
        from: String,
        to: String,
        weight: f32,
    },
}

/// Client-to-server bot debug subscription or interactive authoring request (`botdebug ...`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BotDebugClientRequest {
    /// Subscribe or update active debug layers, selected bot, and inspect radius.
    SetSubscription {
        layers: BotDebugLayers,
        selected_bot: Option<u16>,
        radius: f32,
    },
    /// Apply an interactive goal/route authoring action on the server.
    AuthorGoal(BotGoalAuthorAction),
}

impl BotDebugClientRequest {
    /// Format this request as a single reliable client command (`botdebug ...`).
    #[must_use]
    pub fn format_client_command(&self) -> String {
        match self {
            Self::SetSubscription {
                layers,
                selected_bot,
                radius,
            } => {
                let bot_str = selected_bot.map_or_else(|| "none".to_owned(), |s| s.to_string());
                let clamped_r = sanitize_radius(*radius).round() as i32;
                format!(
                    "{BOT_DEBUG_CLIENT_CMD} sub {:x} {bot_str} {clamped_r}",
                    layers.bits()
                )
            }
            Self::AuthorGoal(action) => match action {
                BotGoalAuthorAction::AddGoal { kind, name, radius } => {
                    let k = sanitize_token(kind, "camp");
                    let n = sanitize_token(name, "GOAL_custom");
                    let r = clamp_positive_f32(*radius, 8.0, 512.0, 64.0).round() as i32;
                    format!("{BOT_DEBUG_CLIENT_CMD} author addgoal {k} {n} {r}")
                }
                BotGoalAuthorAction::ToggleGoal { name, enable } => {
                    let n = sanitize_token(name, "goal");
                    let flag = u8::from(*enable);
                    format!("{BOT_DEBUG_CLIENT_CMD} author toggle {n} {flag}")
                }
                BotGoalAuthorAction::SetPriority { name, priority } => {
                    let n = sanitize_token(name, "goal");
                    let p = clamp_positive_f32(*priority, 0.0, 2.0, 0.5);
                    format!("{BOT_DEBUG_CLIENT_CMD} author priority {n} {p:.2}")
                }
                BotGoalAuthorAction::AddRouteNode { name } => {
                    let n = sanitize_token(name, "ROUTE_node");
                    format!("{BOT_DEBUG_CLIENT_CMD} author addroute {n}")
                }
                BotGoalAuthorAction::LinkRoute { from, to, weight } => {
                    let f = sanitize_token(from, "goal");
                    let t = sanitize_token(to, "ROUTE_node");
                    let w = clamp_positive_f32(*weight, 0.05, 100.0, 1.0);
                    format!("{BOT_DEBUG_CLIENT_CMD} author linkroute {f} {t} {w:.2}")
                }
            },
        }
    }

    /// Parse a reliable client command starting with `botdebug ...`.
    pub fn parse_client_command(raw: &str) -> Result<Self, BotDebugWireError> {
        let tokens: Vec<&str> = raw.split_whitespace().collect();
        if tokens.len() < 2 || !tokens[0].eq_ignore_ascii_case(BOT_DEBUG_CLIENT_CMD) {
            return Err(BotDebugWireError::InvalidCommand(
                "expected 'botdebug <sub|author> ...'".to_owned(),
            ));
        }
        match tokens[1].to_ascii_lowercase().as_str() {
            "sub" => {
                if tokens.len() < 3 {
                    return Err(BotDebugWireError::InvalidCommand(
                        "botdebug sub requires <hex_mask> [bot|none] [radius]".to_owned(),
                    ));
                }
                let mask_raw = u16::from_str_radix(
                    tokens[2]
                        .strip_prefix("0x")
                        .or_else(|| tokens[2].strip_prefix("0X"))
                        .unwrap_or(tokens[2]),
                    16,
                )
                .map_err(|_| {
                    BotDebugWireError::InvalidCommand(format!("invalid layer mask: {}", tokens[2]))
                })?;
                let selected_bot = match tokens.get(3).copied() {
                    None | Some("none" | "off" | "-") => None,
                    Some(slot_str) => {
                        let slot = slot_str.parse::<u16>().map_err(|_| {
                            BotDebugWireError::InvalidCommand(format!(
                                "invalid bot slot: {slot_str}"
                            ))
                        })?;
                        Some(slot)
                    }
                };
                let radius = match tokens.get(4).copied() {
                    None => DEFAULT_DEBUG_INSPECT_RADIUS,
                    Some(r_str) => {
                        let parsed = r_str.parse::<f32>().map_err(|_| {
                            BotDebugWireError::InvalidCommand(format!("invalid radius: {r_str}"))
                        })?;
                        sanitize_radius(parsed)
                    }
                };
                Ok(Self::SetSubscription {
                    layers: BotDebugLayers::from_bits_truncate(mask_raw),
                    selected_bot,
                    radius,
                })
            }
            "author" => {
                if tokens.len() < 4 {
                    return Err(BotDebugWireError::InvalidCommand(
                        "botdebug author requires <addgoal|toggle|priority|addroute|linkroute>"
                            .to_owned(),
                    ));
                }
                match tokens[2].to_ascii_lowercase().as_str() {
                    "addgoal" => {
                        if tokens.len() < 5 {
                            return Err(BotDebugWireError::InvalidCommand(
                                "addgoal requires <kind> <name> [radius]".to_owned(),
                            ));
                        }
                        let kind = truncate_utf8(tokens[3], MAX_DEBUG_TEXT_LEN).to_owned();
                        let name = truncate_utf8(tokens[4], MAX_DEBUG_TEXT_LEN).to_owned();
                        let radius = tokens
                            .get(5)
                            .and_then(|s| s.parse::<f32>().ok())
                            .map_or(64.0, |v| clamp_positive_f32(v, 8.0, 512.0, 64.0));
                        Ok(Self::AuthorGoal(BotGoalAuthorAction::AddGoal {
                            kind,
                            name,
                            radius,
                        }))
                    }
                    "toggle" => {
                        if tokens.len() < 5 {
                            return Err(BotDebugWireError::InvalidCommand(
                                "toggle requires <name> <0|1>".to_owned(),
                            ));
                        }
                        let name = truncate_utf8(tokens[3], MAX_DEBUG_TEXT_LEN).to_owned();
                        let enable = matches!(
                            tokens[4].to_ascii_lowercase().as_str(),
                            "1" | "on" | "true" | "yes"
                        );
                        Ok(Self::AuthorGoal(BotGoalAuthorAction::ToggleGoal {
                            name,
                            enable,
                        }))
                    }
                    "priority" => {
                        if tokens.len() < 5 {
                            return Err(BotDebugWireError::InvalidCommand(
                                "priority requires <name> <0.0..=2.0>".to_owned(),
                            ));
                        }
                        let name = truncate_utf8(tokens[3], MAX_DEBUG_TEXT_LEN).to_owned();
                        let parsed = tokens[4].parse::<f32>().map_err(|_| {
                            BotDebugWireError::InvalidCommand(format!(
                                "invalid priority: {}",
                                tokens[4]
                            ))
                        })?;
                        let priority = clamp_positive_f32(parsed, 0.0, 2.0, 0.5);
                        Ok(Self::AuthorGoal(BotGoalAuthorAction::SetPriority {
                            name,
                            priority,
                        }))
                    }
                    "addroute" => {
                        let name = truncate_utf8(tokens[3], MAX_DEBUG_TEXT_LEN).to_owned();
                        Ok(Self::AuthorGoal(BotGoalAuthorAction::AddRouteNode { name }))
                    }
                    "linkroute" => {
                        if tokens.len() < 5 {
                            return Err(BotDebugWireError::InvalidCommand(
                                "linkroute requires <from> <to> [weight]".to_owned(),
                            ));
                        }
                        let from = truncate_utf8(tokens[3], MAX_DEBUG_TEXT_LEN).to_owned();
                        let to = truncate_utf8(tokens[4], MAX_DEBUG_TEXT_LEN).to_owned();
                        let weight = tokens
                            .get(5)
                            .and_then(|s| s.parse::<f32>().ok())
                            .map_or(1.0, |v| clamp_positive_f32(v, 0.05, 100.0, 1.0));
                        Ok(Self::AuthorGoal(BotGoalAuthorAction::LinkRoute {
                            from,
                            to,
                            weight,
                        }))
                    }
                    other => Err(BotDebugWireError::InvalidCommand(format!(
                        "unknown botdebug author action: {other}"
                    ))),
                }
            }
            other => Err(BotDebugWireError::InvalidCommand(format!(
                "unknown botdebug subcommand: {other}"
            ))),
        }
    }
}

/// Parsed console draw-layer toggle command (`bot draw_nav`, `bot draw_goals`, `debugbot`, etc.).
#[derive(Debug, Clone, PartialEq)]
pub enum BotDebugDrawToggle {
    /// Toggle or explicitly set a specific layer bitmask (`Some(bool)` = explicit, `None` = flip).
    Layer {
        layers: BotDebugLayers,
        enable: Option<bool>,
    },
    /// Enable all layers (`bot draw_all`).
    EnableAll,
    /// Disable all layers (`bot draw_off`).
    DisableAll,
    /// Select a bot slot for detailed inspection (`debugbot <slot>` or `None` for off/nearest).
    SelectBot {
        slot: Option<u16>,
        enable_overlay: bool,
    },
    /// Update inspection radius (`bot draw_radius <units>`).
    SetRadius(f32),
}

/// Parse high-level `bot draw_*` or `debugbot` console command arguments (without the leading
/// command name for `bot`, or with `"debugbot"` as `args[0]`).
#[must_use]
pub fn parse_bot_draw_command(args: &[&str]) -> Option<BotDebugDrawToggle> {
    let first = args.first()?.trim().to_ascii_lowercase();
    if first == "debugbot" {
        let arg = args.get(1).map(|s| s.trim().to_ascii_lowercase());
        return match arg.as_deref() {
            None | Some("nearest" | "auto") => Some(BotDebugDrawToggle::SelectBot {
                slot: None,
                enable_overlay: true,
            }),
            Some("off" | "none" | "-1") => Some(BotDebugDrawToggle::SelectBot {
                slot: None,
                enable_overlay: false,
            }),
            Some(num) => num
                .parse::<u16>()
                .ok()
                .map(|slot| BotDebugDrawToggle::SelectBot {
                    slot: Some(slot),
                    enable_overlay: true,
                }),
        };
    }

    let parse_opt_bool = |tok: Option<&&str>| -> Option<bool> {
        let s = tok?.trim().to_ascii_lowercase();
        match s.as_str() {
            "1" | "on" | "true" | "enable" => Some(true),
            "0" | "off" | "false" | "disable" => Some(false),
            _ => None,
        }
    };

    match first.as_str() {
        "draw_nav" => Some(BotDebugDrawToggle::Layer {
            layers: BotDebugLayers::NAV | BotDebugLayers::OFFMESH,
            enable: parse_opt_bool(args.get(1)),
        }),
        "draw_gates" => Some(BotDebugDrawToggle::Layer {
            layers: BotDebugLayers::GATES,
            enable: parse_opt_bool(args.get(1)),
        }),
        "draw_offmesh" | "draw_links" => Some(BotDebugDrawToggle::Layer {
            layers: BotDebugLayers::OFFMESH,
            enable: parse_opt_bool(args.get(1)),
        }),
        "draw_routes" => Some(BotDebugDrawToggle::Layer {
            layers: BotDebugLayers::ROUTES,
            enable: parse_opt_bool(args.get(1)),
        }),
        "draw_goals" => Some(BotDebugDrawToggle::Layer {
            layers: BotDebugLayers::GOALS,
            enable: parse_opt_bool(args.get(1)),
        }),
        "draw_paths" => Some(BotDebugDrawToggle::Layer {
            layers: BotDebugLayers::PATHS | BotDebugLayers::LOS,
            enable: parse_opt_bool(args.get(1)),
        }),
        "draw_los" => Some(BotDebugDrawToggle::Layer {
            layers: BotDebugLayers::LOS,
            enable: parse_opt_bool(args.get(1)),
        }),
        "draw_brain" | "draw_hud" => Some(BotDebugDrawToggle::Layer {
            layers: BotDebugLayers::BRAIN,
            enable: parse_opt_bool(args.get(1)),
        }),
        "draw_all" => Some(BotDebugDrawToggle::EnableAll),
        "draw_off" | "draw_none" => Some(BotDebugDrawToggle::DisableAll),
        "draw_radius" => args
            .get(1)
            .and_then(|s| s.parse::<f32>().ok())
            .map(|r| BotDebugDrawToggle::SetRadius(sanitize_radius(r))),
        _ => None,
    }
}

/// Clamp and sanitize an inspection radius into `[MIN_DEBUG_INSPECT_RADIUS, MAX_DEBUG_INSPECT_RADIUS]`.
#[inline]
#[must_use]
pub fn sanitize_radius(radius: f32) -> f32 {
    if radius.is_finite() {
        radius.clamp(MIN_DEBUG_INSPECT_RADIUS, MAX_DEBUG_INSPECT_RADIUS)
    } else {
        DEFAULT_DEBUG_INSPECT_RADIUS
    }
}

fn clamp_positive_f32(val: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if val.is_finite() {
        val.clamp(min, max)
    } else {
        fallback
    }
}

fn sanitize_token(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .take(MAX_DEBUG_TEXT_LEN)
        .collect();
    if cleaned.is_empty() {
        fallback.to_owned()
    } else {
        cleaned
    }
}

/// Truncate a UTF-8 string to at most `max_bytes` bytes without splitting a multi-byte char.
#[must_use]
pub fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

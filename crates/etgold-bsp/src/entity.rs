//! Parser and typed accessors for the IBSP v47 `Entities` ASCII lump.

use std::collections::HashMap;

use glam::Vec3;

use crate::error::BspError;

/// A single entity definition parsed from the IBSP `Entities` lump.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BspEntity {
    /// Key-value string properties from the entity block.
    pub properties: HashMap<String, String>,
}

impl BspEntity {
    /// Look up a raw string property by key.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.properties.get(key).map(String::as_str)
    }

    /// Returns the entity's `"classname"` property, if present.
    #[must_use]
    pub fn classname(&self) -> Option<&str> {
        self.get("classname")
    }

    /// Parses the entity's `"origin"` property (`"x y z"`) in native Z-up space.
    #[must_use]
    pub fn origin(&self) -> Option<Vec3> {
        self.get_vec3("origin")
    }

    /// Parses the entity's `"angles"` property (`"pitch yaw roll"`), falling back to scalar
    /// `"angle"` (`Vec3::new(0.0, yaw, 0.0)`) when `"angles"` is absent.
    #[must_use]
    pub fn angles(&self) -> Option<Vec3> {
        if let Some(v) = self.get_vec3("angles") {
            return Some(v);
        }
        self.get_f32("angle").map(|yaw| Vec3::new(0.0, yaw, 0.0))
    }

    /// Returns the entity's `"model"` property (e.g. `"*1"` or `"models/mapobjects/..."`).
    #[must_use]
    pub fn model(&self) -> Option<&str> {
        self.get("model")
    }

    /// If `"model"` refers to an inline BSP brush model (`"*1"`, `"*2"`, ...), returns its index.
    #[must_use]
    pub fn inline_model_index(&self) -> Option<usize> {
        self.model()
            .and_then(|m| m.strip_prefix('*'))
            .and_then(|digits| digits.parse::<usize>().ok())
    }

    /// Parses a whitespace-separated 3-float property into a [`Vec3`].
    #[must_use]
    pub fn get_vec3(&self, key: &str) -> Option<Vec3> {
        parse_vec3(self.get(key)?)
    }

    /// Parses a single `f32` property value.
    #[must_use]
    pub fn get_f32(&self, key: &str) -> Option<f32> {
        self.get(key)?.trim().parse::<f32>().ok()
    }
}

/// Parse a whitespace-separated `"x y z"` triple into a [`Vec3`].
#[must_use]
pub fn parse_vec3(raw: &str) -> Option<Vec3> {
    let mut parts = raw.split_whitespace();
    let x = parts.next()?.parse::<f32>().ok()?;
    let y = parts.next()?.parse::<f32>().ok()?;
    let z = parts.next()?.parse::<f32>().ok()?;
    if parts.next().is_some() || !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return None;
    }
    Some(Vec3::new(x, y, z))
}

/// Parse an IBSP `Entities` lump into a list of [`BspEntity`] records.
///
/// Handles trailing NUL bytes, whitespace, `//` line comments, and `{ "key" "value" ... }` blocks.
pub fn parse_entities(input: &str) -> Result<Vec<BspEntity>, BspError> {
    // Strip trailing NUL terminators commonly emitted by q3map2.
    let trimmed = input.trim_end_matches('\0');
    let bytes = trimmed.as_bytes();
    let mut pos = 0;
    let mut entities = Vec::new();

    loop {
        skip_ws_and_comments(bytes, &mut pos);
        if pos >= bytes.len() {
            break;
        }

        if bytes[pos] != b'{' {
            return Err(BspError::EntityParse {
                offset: pos,
                reason: format!("expected '{{', found '{}'", bytes[pos] as char),
            });
        }
        pos += 1;

        let mut properties = HashMap::new();

        loop {
            skip_ws_and_comments(bytes, &mut pos);
            if pos >= bytes.len() {
                return Err(BspError::EntityParse {
                    offset: pos,
                    reason: "unterminated entity block (missing '}')".to_owned(),
                });
            }

            if bytes[pos] == b'}' {
                pos += 1;
                break;
            }

            let key = parse_quoted_string(trimmed, &mut pos)?;
            skip_ws_and_comments(bytes, &mut pos);
            let value = parse_quoted_string(trimmed, &mut pos)?;
            properties.insert(key, value);
        }

        entities.push(BspEntity { properties });
    }

    Ok(entities)
}

fn skip_ws_and_comments(bytes: &[u8], pos: &mut usize) {
    while *pos < bytes.len() {
        let b = bytes[*pos];
        if b.is_ascii_whitespace() || b == 0 {
            *pos += 1;
        } else if b == b'/' && *pos + 1 < bytes.len() && bytes[*pos + 1] == b'/' {
            *pos += 2;
            while *pos < bytes.len() && bytes[*pos] != b'\n' {
                *pos += 1;
            }
        } else {
            break;
        }
    }
}

fn parse_quoted_string(src: &str, pos: &mut usize) -> Result<String, BspError> {
    let bytes = src.as_bytes();
    if *pos >= bytes.len() || bytes[*pos] != b'"' {
        let found = bytes.get(*pos).map(|&b| b as char);
        return Err(BspError::EntityParse {
            offset: *pos,
            reason: match found {
                Some(ch) => format!("expected '\"', found '{ch}'"),
                None => "unexpected end of input while expecting '\"'".to_owned(),
            },
        });
    }

    let start_quote = *pos;
    *pos += 1;
    let content_start = *pos;

    while *pos < bytes.len() {
        if bytes[*pos] == b'"' {
            let value = src[content_start..*pos].to_owned();
            *pos += 1;
            return Ok(value);
        }
        *pos += 1;
    }

    Err(BspError::EntityParse {
        offset: start_quote,
        reason: "unterminated quoted string".to_owned(),
    })
}

//! Quake / idTech3 `InfoString` (`\key\val\key2\val2`) serialization and validation.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::CvarError;

/// Maximum serialized byte length of an idTech3 `InfoString` (`MAX_INFO_STRING`).
pub const MAX_INFO_STRING: usize = 1024;
/// Maximum buffer size of a big idTech3 `InfoString` (`BIG_INFO_STRING`, used for
/// `CS_SYSTEMINFO` and `MSG_WriteBigString` / `MSG_ReadBigString`).
pub const BIG_INFO_STRING: usize = 8192;

/// A key-value map serialized in Quake / idTech3 `\key\val\key2\val2` wire format.
///
/// Lookups and removals are ASCII case-insensitive, while insertion order and
/// original key casing are preserved.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "InfoStringSerde")]
pub struct InfoString {
    entries: Vec<(String, String)>,
    #[serde(skip_serializing)]
    wire_len: usize,
}

#[derive(Deserialize)]
struct InfoStringSerde {
    entries: Vec<(String, String)>,
}

impl From<InfoStringSerde> for InfoString {
    fn from(raw: InfoStringSerde) -> Self {
        let wire_len = raw.entries.iter().map(|(k, v)| 2 + k.len() + v.len()).sum();
        Self {
            entries: raw.entries,
            wire_len,
        }
    }
}

impl InfoString {
    /// Creates an empty `InfoString`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            wire_len: 0,
        }
    }

    /// Returns `true` if `key` is a valid `InfoString` key (non-empty and free of `\`, `"`, `;`).
    #[must_use]
    pub fn is_valid_key(key: &str) -> bool {
        !key.is_empty() && !contains_forbidden_info_char(key)
    }

    /// Returns `true` if `val` is a valid `InfoString` value (free of `\`, `"`, `;`).
    #[must_use]
    pub fn is_valid_value(val: &str) -> bool {
        !contains_forbidden_info_char(val)
    }

    /// Validates a serialized wire `InfoString` per idTech3 `Info_Validate` rules.
    ///
    /// Rejects strings longer than [`MAX_INFO_STRING`] bytes, strings containing `"` or `;`,
    /// empty keys, or unpaired trailing keys.
    #[must_use]
    pub fn validate(s: &str) -> bool {
        Self::validate_bounded(s, MAX_INFO_STRING)
    }

    /// Validates a serialized wire `InfoString` against [`BIG_INFO_STRING`] (`BIG_INFO_STRING - 1`
    /// non-NUL wire bytes, matching `MSG_WriteBigString` and C `Info_SetValueForKey_Big`).
    #[must_use]
    pub fn validate_big(s: &str) -> bool {
        Self::validate_bounded(s, BIG_INFO_STRING - 1)
    }

    /// Validates a serialized wire `InfoString` with a caller-supplied maximum byte length.
    #[must_use]
    pub fn validate_bounded(s: &str, max_len: usize) -> bool {
        if s.len() > max_len {
            return false;
        }
        if s.contains(['"', ';']) {
            return false;
        }
        if s.is_empty() {
            return true;
        }

        let body = s.strip_prefix('\\').unwrap_or(s);
        let mut parts = body.split('\\');
        while let Some(key) = parts.next() {
            if key.is_empty() {
                return false;
            }
            if parts.next().is_none() {
                return false;
            }
        }
        true
    }

    /// Parses an idTech3 `\key\val\key2\val2` wire string into an `InfoString`.
    ///
    /// Leading `\` is optional. Duplicate keys (case-insensitive) overwrite earlier values.
    /// Malformed empty keys or an unpaired trailing key are ignored without panicking.
    #[must_use]
    pub fn parse(s: &str) -> Self {
        let mut info = Self::new();
        if s.is_empty() {
            return info;
        }

        let body = s.strip_prefix('\\').unwrap_or(s);
        let mut parts = body.split('\\');
        while let Some(key) = parts.next() {
            let Some(val) = parts.next() else {
                break;
            };
            if key.is_empty() {
                continue;
            }
            if let Some(existing) = info
                .entries
                .iter_mut()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
            {
                info.wire_len = info.wire_len - existing.1.len() + val.len();
                val.clone_into(&mut existing.1);
            } else {
                info.wire_len += 2 + key.len() + val.len();
                info.entries.push((key.to_string(), val.to_string()));
            }
        }
        info
    }

    /// Looks up a value by key (ASCII case-insensitive).
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    /// Sets or updates a key-value pair, rejecting invalid characters (`\`, `"`, `;`)
    /// and enforcing [`MAX_INFO_STRING`].
    pub fn set(&mut self, key: &str, val: &str) -> Result<(), CvarError> {
        self.set_bounded(key, val, MAX_INFO_STRING)
    }

    /// Sets or updates a key-value pair under the [`BIG_INFO_STRING`] limit (`BIG_INFO_STRING - 1`
    /// non-NUL wire bytes, matching `Info_SetValueForKey_Big` and `MSG_WriteBigString`).
    pub fn set_big(&mut self, key: &str, val: &str) -> Result<(), CvarError> {
        self.set_bounded(key, val, BIG_INFO_STRING - 1)
    }

    /// Sets or updates a key-value pair, rejecting invalid characters (`\`, `"`, `;`)
    /// and enforcing `max_len` serialized wire bytes.
    pub fn set_bounded(&mut self, key: &str, val: &str, max_len: usize) -> Result<(), CvarError> {
        if !Self::is_valid_key(key) {
            return Err(CvarError::InvalidInfoKey(key.to_string()));
        }
        if !Self::is_valid_value(val) {
            return Err(CvarError::InvalidInfoValue {
                key: key.to_string(),
                value: val.to_string(),
            });
        }

        if let Some(idx) = self
            .entries
            .iter()
            .position(|(k, _)| k.eq_ignore_ascii_case(key))
        {
            let new_wire_len = self.wire_len - self.entries[idx].1.len() + val.len();
            if new_wire_len > max_len {
                return Err(CvarError::InfoStringTooLong {
                    actual: new_wire_len,
                    max: max_len,
                });
            }
            val.clone_into(&mut self.entries[idx].1);
            self.wire_len = new_wire_len;
        } else {
            let new_wire_len = self.wire_len + 2 + key.len() + val.len();
            if new_wire_len > max_len {
                return Err(CvarError::InfoStringTooLong {
                    actual: new_wire_len,
                    max: max_len,
                });
            }
            self.entries.push((key.to_string(), val.to_string()));
            self.wire_len = new_wire_len;
        }

        Ok(())
    }

    /// Removes a key (ASCII case-insensitive), returning its previous value if present.
    pub fn remove(&mut self, key: &str) -> Option<String> {
        let idx = self
            .entries
            .iter()
            .position(|(k, _)| k.eq_ignore_ascii_case(key))?;
        let (k, v) = self.entries.remove(idx);
        self.wire_len -= 2 + k.len() + v.len();
        Some(v)
    }

    /// Serializes this `InfoString` to `\key\val\key2\val2` wire format.
    #[must_use]
    pub fn to_wire_string(&self) -> String {
        let mut out = String::with_capacity(self.wire_len);
        for (k, v) in &self.entries {
            out.push('\\');
            out.push_str(k);
            out.push('\\');
            out.push_str(v);
        }
        out
    }

    /// Returns the serialized byte length of this `InfoString`.
    #[must_use]
    pub fn wire_len(&self) -> usize {
        self.wire_len
    }

    /// Returns the number of key-value entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if there are no key-value entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns `true` if `key` is present (ASCII case-insensitive).
    #[must_use]
    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Iterates over all `(key, value)` pairs in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    /// Removes all entries.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.wire_len = 0;
    }
}

impl fmt::Display for InfoString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (k, v) in &self.entries {
            f.write_str("\\")?;
            f.write_str(k)?;
            f.write_str("\\")?;
            f.write_str(v)?;
        }
        Ok(())
    }
}

/// An idTech3 `InfoString` builder bounded by [`BIG_INFO_STRING`] (`8192` bytes including NUL,
/// i.e. up to `8191` serialized wire bytes) for `CS_SYSTEMINFO` (`Info_SetValueForKey_Big`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BigInfoString(InfoString);

impl BigInfoString {
    /// Creates an empty `BigInfoString`.
    #[must_use]
    pub fn new() -> Self {
        Self(InfoString::new())
    }

    /// Validates a serialized wire `BigInfoString` (`<= BIG_INFO_STRING - 1` wire bytes).
    #[must_use]
    pub fn validate(s: &str) -> bool {
        InfoString::validate_big(s)
    }

    /// Parses an idTech3 `\key\val\key2\val2` wire string into a `BigInfoString`.
    #[must_use]
    pub fn parse(s: &str) -> Self {
        Self(InfoString::parse(s))
    }

    /// Looks up a value by key (ASCII case-insensitive).
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key)
    }

    /// Sets or updates a key-value pair, rejecting invalid characters (`\`, `"`, `;`) and
    /// enforcing `BIG_INFO_STRING - 1` (8191) wire bytes so the NUL-terminated string always fits
    /// in `MSG_WriteBigString`'s 8192-byte buffer.
    pub fn set(&mut self, key: &str, val: &str) -> Result<(), CvarError> {
        self.0.set_big(key, val)
    }

    /// Removes a key (ASCII case-insensitive), returning its previous value if present.
    pub fn remove(&mut self, key: &str) -> Option<String> {
        self.0.remove(key)
    }

    /// Serializes this `BigInfoString` to `\key\val\key2\val2` wire format.
    #[must_use]
    pub fn to_wire_string(&self) -> String {
        self.0.to_wire_string()
    }

    /// Returns the serialized byte length of this `BigInfoString`.
    #[must_use]
    pub fn wire_len(&self) -> usize {
        self.0.wire_len()
    }

    /// Returns the number of key-value entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Returns `true` if there are no key-value entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns `true` if `key` is present (ASCII case-insensitive).
    #[must_use]
    pub fn contains_key(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }

    /// Iterates over all `(key, value)` pairs in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter()
    }

    /// Removes all entries.
    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Borrows the underlying [`InfoString`].
    #[must_use]
    pub const fn as_info_string(&self) -> &InfoString {
        &self.0
    }

    /// Consumes this wrapper and returns the underlying [`InfoString`].
    #[must_use]
    pub fn into_info_string(self) -> InfoString {
        self.0
    }
}

impl fmt::Display for BigInfoString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl From<InfoString> for BigInfoString {
    fn from(info: InfoString) -> Self {
        Self(info)
    }
}

impl From<BigInfoString> for InfoString {
    fn from(big: BigInfoString) -> Self {
        big.0
    }
}

fn contains_forbidden_info_char(s: &str) -> bool {
    s.contains(['\\', '"', ';'])
}

/// The value of the first `key` (ASCII case-insensitive) in a raw `\key\value\...` string,
/// or `None` when the key is absent (an empty value is `Some("")`).
#[must_use]
pub fn info_value<'a>(info: &'a str, key: &str) -> Option<&'a str> {
    let mut parts = info.strip_prefix('\\').unwrap_or(info).split('\\');
    while let (Some(k), Some(v)) = (parts.next(), parts.next()) {
        if k.eq_ignore_ascii_case(key) {
            return Some(v);
        }
    }
    None
}

/// `Info_ValueForKey`: [`info_value`], or `""` when absent.
#[must_use]
pub fn info_value_for_key<'a>(info: &'a str, key: &str) -> &'a str {
    info_value(info, key).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_value_for_key_first_match_wins() {
        let info = r"\name\a\Rate\1\name\b\dangling";
        assert_eq!(info_value_for_key(info, "NAME"), "a");
        assert_eq!(info_value_for_key(info, "rate"), "1");
        assert_eq!(info_value_for_key(info, "dangling"), "");
        assert_eq!(info_value_for_key(info, "missing"), "");
        assert_eq!(info_value_for_key("k\\v", "k"), "v");
        assert_eq!(info_value(r"\a\\b\1", "A"), Some(""));
        assert_eq!(info_value(r"\a\\b\1", "c"), None);
    }

    #[test]
    fn parse_and_roundtrip_wire_string() {
        let raw = r"\name\^1ETPlayer\rate\25000\snaps\20\cl_punkbuster\0";
        let info = InfoString::parse(raw);

        assert_eq!(info.len(), 4);
        assert!(!info.is_empty());
        assert_eq!(info.get("name"), Some("^1ETPlayer"));
        assert_eq!(info.get("NAME"), Some("^1ETPlayer"));
        assert_eq!(info.get("Rate"), Some("25000"));
        assert_eq!(info.get("snaps"), Some("20"));
        assert_eq!(info.get("cl_punkbuster"), Some("0"));
        assert_eq!(info.get("missing"), None);
        assert_eq!(info.to_wire_string(), raw);
        assert_eq!(info.to_string(), raw);
        assert_eq!(InfoString::parse(&info.to_wire_string()), info);
    }

    #[test]
    fn parse_without_leading_backslash_and_duplicates() {
        let info = InfoString::parse(r"name\First\rate\10000\NAME\Second");
        assert_eq!(info.len(), 2);
        assert_eq!(info.get("name"), Some("Second"));
        assert_eq!(info.get("rate"), Some("10000"));
        assert_eq!(info.to_wire_string(), r"\name\Second\rate\10000");
    }

    #[test]
    fn parse_empty_values_and_dangling_key() {
        let info = InfoString::parse(r"\a\\b\2\dangling");
        assert_eq!(info.len(), 2);
        assert_eq!(info.get("a"), Some(""));
        assert_eq!(info.get("b"), Some("2"));
        assert_eq!(info.get("dangling"), None);
        assert!(InfoString::parse("").is_empty());
    }

    #[test]
    fn set_update_and_remove_case_insensitive() {
        let mut info = InfoString::new();
        info.set("name", "Soldier").unwrap();
        info.set("rate", "25000").unwrap();
        info.set("NAME", "Medic").unwrap();

        assert_eq!(info.len(), 2);
        assert_eq!(info.get("name"), Some("Medic"));
        assert!(info.contains_key("RATE"));

        assert_eq!(info.remove("Rate"), Some("25000".to_string()));
        assert_eq!(info.remove("rate"), None);
        assert_eq!(info.to_wire_string(), r"\name\Medic");
        assert_eq!(info.wire_len(), info.to_wire_string().len());
        assert_eq!(info.to_string(), r"\name\Medic");

        info.clear();
        assert_eq!(info.wire_len(), 0);
        assert_eq!(info.to_string(), "");
    }

    #[test]
    fn set_rejects_invalid_characters() {
        let mut info = InfoString::new();

        for bad_key in ["", r"a\b", r#"a"b"#, "a;b"] {
            assert!(matches!(
                info.set(bad_key, "ok"),
                Err(CvarError::InvalidInfoKey(_))
            ));
        }

        for bad_val in [r"a\b", r#"a"b"#, "a;b"] {
            assert!(matches!(
                info.set("ok", bad_val),
                Err(CvarError::InvalidInfoValue { .. })
            ));
        }
        assert!(info.is_empty());
    }

    #[test]
    fn set_enforces_max_info_string_length() {
        let mut info = InfoString::new();
        // `\k\` is 3 bytes, plus 1021 bytes = 1024 bytes exact fit.
        let exact_val = "x".repeat(MAX_INFO_STRING - 3);
        info.set("k", &exact_val).unwrap();
        assert_eq!(info.to_wire_string().len(), MAX_INFO_STRING);
        assert!(InfoString::validate(&info.to_wire_string()));

        // Adding another key must fail with InfoStringTooLong.
        let err = info.set("b", "1").unwrap_err();
        assert_eq!(
            err,
            CvarError::InfoStringTooLong {
                actual: MAX_INFO_STRING + 4,
                max: MAX_INFO_STRING,
            }
        );

        // Growing the existing key past MAX_INFO_STRING must also fail.
        let too_big = "x".repeat(MAX_INFO_STRING - 2);
        let err = info.set("k", &too_big).unwrap_err();
        assert_eq!(
            err,
            CvarError::InfoStringTooLong {
                actual: MAX_INFO_STRING + 1,
                max: MAX_INFO_STRING,
            }
        );
    }

    #[test]
    fn validate_checks_rules_and_bounds() {
        assert!(InfoString::validate(""));
        assert!(InfoString::validate(r"\name\Player\rate\25000"));
        assert!(InfoString::validate(r"name\Player"));
        assert!(InfoString::validate(r"\empty\"));

        assert!(!InfoString::validate(r"\name\Bad;Val"));
        assert!(!InfoString::validate(r#"\name\Bad"Val"#));
        assert!(!InfoString::validate(r"\unpaired"));
        assert!(!InfoString::validate(r"\\emptykey"));
        assert!(!InfoString::validate(r"\"));
        assert!(!InfoString::validate(r"\a\1\"));

        let overlong = format!(r"\a\{}", "z".repeat(MAX_INFO_STRING));
        assert!(!InfoString::validate(&overlong));
    }

    #[test]
    fn big_info_string_supports_systeminfo_over_1024_and_enforces_8192_cap() {
        let mut big = BigInfoString::new();
        let pak_list = (0..120)
            .map(|i| format!("-123456{i:03}"))
            .collect::<Vec<_>>()
            .join(" ");
        let pak_names = (0..120)
            .map(|i| format!("custom_map_pack_{i:03}"))
            .collect::<Vec<_>>()
            .join(" ");

        big.set("sv_serverid", "42").unwrap();
        big.set("sv_pure", "1").unwrap();
        big.set("sv_paks", &pak_list).unwrap();
        big.set("sv_pakNames", &pak_names).unwrap();

        let wire = big.to_wire_string();
        assert!(wire.len() > MAX_INFO_STRING);
        assert!(wire.len() < BIG_INFO_STRING);
        assert!(BigInfoString::validate(&wire));
        assert!(!InfoString::validate(&wire));
        assert_eq!(
            BigInfoString::parse(&wire).get("sv_pakNames"),
            Some(pak_names.as_str())
        );

        // Exact `BIG_INFO_STRING - 1` (8191) byte fit succeeds, 8192 fails cleanly.
        let mut exact = BigInfoString::new();
        let max_val = "x".repeat(BIG_INFO_STRING - 1 - 3);
        exact.set("k", &max_val).unwrap();
        assert_eq!(exact.wire_len(), BIG_INFO_STRING - 1);
        assert!(BigInfoString::validate(&exact.to_wire_string()));

        let err = exact.set("b", "1").unwrap_err();
        assert_eq!(
            err,
            CvarError::InfoStringTooLong {
                actual: BIG_INFO_STRING - 1 + 4,
                max: BIG_INFO_STRING - 1,
            }
        );

        let too_big = "x".repeat(BIG_INFO_STRING - 3);
        let err = exact.set("k", &too_big).unwrap_err();
        assert_eq!(
            err,
            CvarError::InfoStringTooLong {
                actual: BIG_INFO_STRING,
                max: BIG_INFO_STRING - 1,
            }
        );
    }
}

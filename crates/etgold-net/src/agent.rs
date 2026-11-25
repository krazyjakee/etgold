//! Server user agent parsing from the `getinfo` `version` key (`Com_ParseUA` in `qcommon/common.c`)
//! and automatic [`ProtocolProfile`] selection (issue #51).

use serde::{Deserialize, Serialize};

use crate::protocol::ProtocolProfile;

/// ET:Legacy engine product label (`PRODUCT_LABEL`).
pub const PRODUCT_LABEL: &str = "ET Legacy";

/// Basic ET:Legacy compatibility bit (`BITS(1)`).
pub const UA_COMPAT_BASIC: u32 = 0x1;
/// ET:Legacy >= 2.81.1 (authentication) compatibility bits (`BITS(2)`).
pub const UA_COMPAT_AUTH: u32 = 0x3;

/// Pack an ET:Legacy version (`ETL_VERSION`).
#[must_use]
pub const fn etl_version(major: u32, minor: u32, patch: u32, commit: u32) -> u32 {
    ((major & 255) << 24) ^ ((minor & 255) << 16) ^ ((patch & 255) << 8) ^ (commit & 255)
}

/// Engine information about the other end of the connection (`userAgent_t`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserAgent {
    /// Compatibility bit field (`0` for vanilla / unknown engines).
    pub compatible: u32,
    /// Full version string as advertised.
    pub string: String,
    /// Dotted engine version (e.g. `2.83.2`), empty if not an ET:Legacy agent.
    pub version: String,
    /// Packed version (`ETL_VERSION`), `0` if unknown.
    pub version_int: u32,
}

impl UserAgent {
    /// Parse a server `version` value (`Com_ParseUA`).
    #[must_use]
    pub fn parse(version: &str) -> Self {
        let mut ua = Self {
            string: version.chars().take(63).collect(),
            ..Self::default()
        };
        let Some(rest) = version.strip_prefix(PRODUCT_LABEL) else {
            return ua;
        };
        ua.compatible = UA_COMPAT_BASIC;

        if let Some(ver) = rest.strip_prefix(" v") {
            ua.version = ver
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .take(17)
                .collect();
            if !ua.version.is_empty() {
                let (major, minor, patch, commit) = parse_version_numbers(ver);
                ua.version_int = etl_version(major, minor, patch, commit);
            }
        }

        if etl_version(2, 81, 1, 0) <= ua.version_int {
            ua.compatible = UA_COMPAT_AUTH;
        }
        ua
    }

    /// `Com_IsCompatible(ua, flag)`: every bit of `flag` must be set, so multi-bit masks such as
    /// [`UA_COMPAT_AUTH`] (`0x3`) do not match agents that only have [`UA_COMPAT_BASIC`].
    #[must_use]
    pub fn is_compatible(&self, flag: u32) -> bool {
        flag != 0 && (self.compatible & flag) == flag
    }

    /// Wire dialect implied by this agent: ET:Legacy agents speak the ET:Legacy dialect, everything
    /// else (vanilla 2.60b, missing `version`) is treated as [`ProtocolProfile::Et260b`].
    #[must_use]
    pub fn profile(&self) -> ProtocolProfile {
        if self.is_compatible(UA_COMPAT_BASIC) {
            ProtocolProfile::EtLegacy
        } else {
            ProtocolProfile::Et260b
        }
    }
}

/// `sscanf("%2i.%3i.%2i-%4i")`: each field stops at the first mismatch, later fields stay `0`.
fn parse_version_numbers(s: &str) -> (u32, u32, u32, u32) {
    let mut out = [0u32; 4];
    let widths = [2usize, 3, 2, 4];
    let seps = ['.', '.', '-'];
    let mut rest = s;
    for (i, &width) in widths.iter().enumerate() {
        let digits: String = rest
            .chars()
            .take(width)
            .take_while(char::is_ascii_digit)
            .collect();
        if digits.is_empty() {
            break;
        }
        out[i] = digits.parse().unwrap_or(0);
        rest = &rest[digits.len()..];
        if i < seps.len() {
            match rest.strip_prefix(seps[i]) {
                Some(r) => rest = r,
                None => break,
            }
        }
    }
    (out[0], out[1], out[2], out[3])
}

impl ProtocolProfile {
    /// Pick the dialect from a server's `getinfo` `version` key (`CL_ServerInfoPacketCheck`).
    #[must_use]
    pub fn from_server_version(version: Option<&str>) -> Self {
        UserAgent::parse(version.unwrap_or_default()).profile()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etlegacy_agents_are_detected() {
        let ua = UserAgent::parse("ET Legacy v2.83.2 linux-x86_64");
        assert_eq!(ua.version, "2.83.2");
        assert_eq!(ua.version_int, etl_version(2, 83, 2, 0));
        assert!(ua.is_compatible(0x2));
        assert_eq!(ua.profile(), ProtocolProfile::EtLegacy);

        let old = UserAgent::parse("ET Legacy v2.76-12-gdeadbee linux-i386");
        assert_eq!(old.compatible, UA_COMPAT_BASIC);
        assert_eq!(old.profile(), ProtocolProfile::EtLegacy);
        // Regression for #179: pre-2.81.1 servers lack the auth bits.
        assert!(old.is_compatible(UA_COMPAT_BASIC));
        assert!(!old.is_compatible(UA_COMPAT_AUTH));
        assert!(ua.is_compatible(UA_COMPAT_AUTH));
        assert!(!UserAgent::parse("ET 2.60b").is_compatible(UA_COMPAT_BASIC));

        let dev = UserAgent::parse("ET Legacy v2.82.0-153-g1234abc linux-x86_64");
        assert_eq!(dev.version_int, etl_version(2, 82, 0, 153));
    }

    #[test]
    fn vanilla_or_missing_version_is_260b() {
        assert_eq!(
            ProtocolProfile::from_server_version(Some("ET 2.60b linux-i386 May  8 2006")),
            ProtocolProfile::Et260b
        );
        assert_eq!(
            ProtocolProfile::from_server_version(None),
            ProtocolProfile::Et260b
        );
        assert_eq!(
            ProtocolProfile::from_server_version(Some("ET Legacy v2.83.2 linux-x86_64")),
            ProtocolProfile::EtLegacy
        );
    }
}

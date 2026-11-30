//! Server-enforced client cvar restrictions (ET:Legacy `sv_cvar`, published in the `CS_SVCVAR`
//! configstring): `CG_UpdateSvCvars` / `CG_ProcessCvars` / `CG_RestoreProfile`
//! (`src/cgame/cg_servercmds.c`, `cg_view.c`, `cg_main.c` @ `etlegacy/etlegacy@9a1318e`).
//!
//! `CS_SVCVAR` is an info string `\N\<count>\V0\<mode> <cvar> <val1> [val2]\V1\...`. Every
//! frame the client forces each listed cvar back into range; the user's original values are
//! backed up the first time a cvar is restricted and restored on disconnect.

use crate::{CvarError, CvarFlags, CvarRegistry, InfoString};

/// Maximum number of rules (`MAX_SVCVARS`).
pub const MAX_SVCVARS: usize = 128;

/// Rule comparison mode (`SVC_*` in `bg_public.h`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvCvarMode {
    /// `SVC_EQUAL` (`0`): value must equal `val1`.
    Equal,
    /// `SVC_GREATER` (`1`): value must be `> val1`.
    Greater,
    /// `SVC_GREATEREQUAL` (`2`): value must be `>= val1`.
    GreaterEqual,
    /// `SVC_LOWER` (`3`): value must be `< val1`.
    Lower,
    /// `SVC_LOWEREQUAL` (`4`): value must be `<= val1`.
    LowerEqual,
    /// `SVC_INSIDE` (`5`): value must be within `[val1, val2]` (`0` disables a bound).
    Inside,
    /// `SVC_OUTSIDE` (`6`): value must be outside `[val1, val2]`.
    Outside,
    /// `SVC_INCLUDE` (`7`): value must contain `val1`, else it becomes `val2`.
    Include,
    /// `SVC_EXCLUDE` (`8`): value must not contain `val1`, else it becomes `val2`.
    Exclude,
    /// `SVC_WITHBITS` (`9`): value must have the `val1` bits set.
    WithBits,
    /// `SVC_WITHOUTBITS` (`10`): value must have the `val1` bits cleared.
    WithoutBits,
}

impl SvCvarMode {
    /// Mode from its `SVC_*` number.
    #[must_use]
    pub fn from_i32(mode: i32) -> Option<Self> {
        Some(match mode {
            0 => Self::Equal,
            1 => Self::Greater,
            2 => Self::GreaterEqual,
            3 => Self::Lower,
            4 => Self::LowerEqual,
            5 => Self::Inside,
            6 => Self::Outside,
            7 => Self::Include,
            8 => Self::Exclude,
            9 => Self::WithBits,
            10 => Self::WithoutBits,
            _ => return None,
        })
    }
}

/// One `sv_cvar` restriction (`svCvar_t`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SvCvarRule {
    /// Comparison mode.
    pub mode: SvCvarMode,
    /// Restricted cvar.
    pub name: String,
    /// First value.
    pub val1: String,
    /// Optional second value (empty when absent).
    pub val2: String,
}

/// C `atoi` into `i64`, saturating on overflow.
#[must_use]
pub fn c_atoi_i64(s: &str) -> i64 {
    let s = s.trim_start();
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let mut v: i64 = 0;
    for b in digits.bytes().take_while(u8::is_ascii_digit) {
        v = v.saturating_mul(10).saturating_add(i64::from(b - b'0'));
    }
    if neg { v.saturating_neg() } else { v }
}

/// C `atoi` into `i32`, clamping to `i32::MIN..=i32::MAX`.
#[must_use]
pub fn c_atoi(s: &str) -> i32 {
    c_atoi_i64(s).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// C `atof`: the longest leading decimal float prefix, `0.0` if none.
#[must_use]
pub fn c_atof(s: &str) -> f32 {
    let s = s.trim_start();
    let b = s.as_bytes();
    let mut end = 0;
    if matches!(b.first(), Some(b'-' | b'+')) {
        end = 1;
    }
    let mut seen_digit = false;
    while end < b.len() && b[end].is_ascii_digit() {
        end += 1;
        seen_digit = true;
    }
    if end < b.len() && b[end] == b'.' {
        end += 1;
        while end < b.len() && b[end].is_ascii_digit() {
            end += 1;
            seen_digit = true;
        }
    }
    if !seen_digit {
        return 0.0;
    }
    if end < b.len() && matches!(b[end], b'e' | b'E') {
        let mut exp_end = end + 1;
        if matches!(b.get(exp_end), Some(b'-' | b'+')) {
            exp_end += 1;
        }
        let digits_start = exp_end;
        while exp_end < b.len() && b[exp_end].is_ascii_digit() {
            exp_end += 1;
        }
        if exp_end > digits_start {
            end = exp_end;
        }
    }
    s[..end].parse().unwrap_or(0.0)
}

/// `va("%8.4f", v)`.
fn fmt_float(v: f32) -> String {
    format!("{v:8.4}")
}

impl SvCvarRule {
    /// Parses a `V<n>` value: `<mode> <cvar> <val1> [val2]` (space separated, `strtok`).
    ///
    /// Rules containing console command separators or quotes (`;`, `"`, `\r`, `\n`) are rejected.
    #[must_use]
    pub fn parse(spec: &str) -> Option<Self> {
        if spec.contains([';', '"', '\r', '\n']) {
            return None;
        }
        let mut tokens = spec.split(' ').filter(|t| !t.is_empty());
        let mode = SvCvarMode::from_i32(c_atoi(tokens.next()?))?;
        let name = tokens.next()?.to_owned();
        let val1 = tokens.next().unwrap_or_default().to_owned();
        let val2 = tokens.next().unwrap_or_default().to_owned();
        Some(Self {
            mode,
            name,
            val1,
            val2,
        })
    }

    /// `CG_ProcessCvars` for one rule: the value the cvar must be forced to, or `None` when
    /// `current` already satisfies the rule.
    #[must_use]
    pub fn enforce(&self, current: &str) -> Option<String> {
        let (v1, v2) = (self.val1.as_str(), self.val2.as_str());
        let cval_f = c_atof(current);
        let val1_f = c_atof(v1);
        let val2_f = c_atof(v2);
        let cval_i = c_atoi(current);
        let val1_i = c_atoi(v1);
        let val2_i = c_atoi(v2);
        let cval_is_f = current.contains('.');
        let val1_is_f = v1.contains('.');
        let val2_is_f = v2.contains('.');

        let unlimited_maxfps = self.name.eq_ignore_ascii_case("com_maxfps") && cval_i <= 0;

        let forced = match self.mode {
            SvCvarMode::Equal => (!v1.eq_ignore_ascii_case(current)).then(|| v1.to_owned()),
            SvCvarMode::Greater => {
                if unlimited_maxfps {
                    // `com_maxfps 0` means unlimited (+inf) FPS; satisfy `> val1` without capping
                    // the player down to the minimum floor.
                    Some(val1_i.saturating_add(1).max(1000).to_string())
                } else {
                    (cval_f <= val1_f).then(|| {
                        if cval_is_f || val1_is_f {
                            fmt_float(val1_f + 0.0001)
                        } else {
                            val1_i.wrapping_add(1).to_string()
                        }
                    })
                }
            }
            SvCvarMode::GreaterEqual => {
                if unlimited_maxfps {
                    Some(val1_i.max(1000).to_string())
                } else {
                    (cval_f < val1_f).then(|| v1.to_owned())
                }
            }
            SvCvarMode::Lower => {
                if unlimited_maxfps {
                    Some(if cval_is_f || val1_is_f {
                        fmt_float(val1_f - 0.0001)
                    } else {
                        val1_i.saturating_sub(1).max(1).to_string()
                    })
                } else {
                    (cval_f >= val1_f).then(|| {
                        if cval_is_f || val1_is_f {
                            fmt_float(val1_f - 0.0001)
                        } else {
                            val1_i.wrapping_sub(1).to_string()
                        }
                    })
                }
            }
            SvCvarMode::LowerEqual => {
                if unlimited_maxfps {
                    Some(if cval_is_f || val1_is_f {
                        fmt_float(val1_f)
                    } else {
                        val1_i.to_string()
                    })
                } else {
                    (cval_f > val1_f).then(|| {
                        if cval_is_f || val1_is_f {
                            fmt_float(val1_f)
                        } else {
                            val1_i.to_string()
                        }
                    })
                }
            }
            SvCvarMode::Inside => {
                if unlimited_maxfps {
                    // `com_maxfps 0` means Unlimited (+inf) FPS. Under a server range such as
                    // ET:Legacy's default `sv_cvar com_maxfps IN 40 125`, clamp to the allowed
                    // ceiling (`val2`) rather than the floor (`val1` = 40 FPS).
                    if val2_f != 0.0 || val2_i != 0 {
                        Some(v2.to_owned())
                    } else if val1_f != 0.0 || val1_i != 0 {
                        Some(val1_i.max(1000).to_string())
                    } else {
                        None
                    }
                } else {
                    let mut out = None;
                    if (val1_f != 0.0 || val1_i != 0) && cval_f < val1_f {
                        out = Some(v1.to_owned());
                    }
                    if (val2_f != 0.0 || val2_i != 0) && cval_f > val2_f {
                        out = Some(v2.to_owned());
                    }
                    out
                }
            }
            SvCvarMode::Outside => {
                let mut out = None;
                if (val1_f != 0.0 || val1_i != 0)
                    && cval_f >= val1_f
                    && (val2_f == 0.0 || cval_f < val2_f)
                {
                    out = Some(if cval_is_f || val1_is_f {
                        fmt_float(val1_f - 0.0001)
                    } else {
                        val1_i.wrapping_sub(1).to_string()
                    });
                }
                if (val2_f != 0.0 || val2_i != 0) && cval_f <= val2_f && cval_f > val1_f {
                    out = Some(if cval_is_f || val2_is_f {
                        fmt_float(val2_f + 0.0001)
                    } else {
                        val2_i.wrapping_add(1).to_string()
                    });
                }
                out
            }
            SvCvarMode::Include => (!current.contains(v1)).then(|| v2.to_owned()),
            SvCvarMode::Exclude => current.contains(v1).then(|| v2.to_owned()),
            SvCvarMode::WithBits => {
                (cval_i & val1_i == 0).then(|| cval_i.wrapping_add(val1_i).to_string())
            }
            SvCvarMode::WithoutBits => {
                (cval_i & val1_i != 0).then(|| cval_i.wrapping_sub(val1_i).to_string())
            }
        };
        forced.filter(|v| v != current)
    }
}

/// Parses a `CS_SVCVAR` info string (`CG_UpdateSvCvars`).
#[must_use]
pub fn parse_sv_cvars(configstring: &str) -> Vec<SvCvarRule> {
    let info = InfoString::parse(configstring);
    let count = info.get("N").map_or(0, c_atoi).clamp(0, MAX_SVCVARS as i32) as usize;
    (0..count)
        .filter_map(|i| info.get(&format!("V{i}")).and_then(SvCvarRule::parse))
        .collect()
}

/// Client-side `sv_cvar` state: the active rules and the user's backed-up values.
#[derive(Debug, Clone, Default)]
pub struct SvCvarEnforcer {
    source: String,
    rules: Vec<SvCvarRule>,
    /// `(cvar, original value)` in first-restricted order (`cg.cvarBackups`).
    backups: Vec<(String, Option<String>)>,
}

impl SvCvarEnforcer {
    /// Creates an enforcer without rules.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Active rules.
    #[must_use]
    pub fn rules(&self) -> &[SvCvarRule] {
        &self.rules
    }

    /// Backed-up user values (`None` when the cvar did not exist).
    #[must_use]
    pub fn backups(&self) -> &[(String, Option<String>)] {
        &self.backups
    }

    /// `CG_UpdateSvCvars`: re-parses `configstring` when it changed and backs up the current
    /// value of every newly restricted cvar (first value wins). Returns `true` on change.
    pub fn update(&mut self, configstring: &str, cvars: &CvarRegistry) -> bool {
        if configstring == self.source {
            return false;
        }
        configstring.clone_into(&mut self.source);
        self.rules = parse_sv_cvars(configstring);
        for rule in &self.rules {
            if !self
                .backups
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case(&rule.name))
            {
                let value = cvars.get_str(&rule.name).map(ToOwned::to_owned);
                self.backups.push((rule.name.clone(), value));
            }
        }
        true
    }

    /// The `(cvar, forced value)` writes `CG_ProcessCvars` would make now, without applying
    /// them. Rules are evaluated in order against the progressively updated values.
    #[must_use]
    pub fn violations(&self, cvars: &CvarRegistry) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        for rule in &self.rules {
            let current = out
                .iter()
                .rev()
                .find(|(name, _)| name.eq_ignore_ascii_case(&rule.name))
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| cvars.get_str(&rule.name).unwrap_or_default().to_owned());
            if let Some(forced) = rule.enforce(&current) {
                out.push((rule.name.clone(), forced));
            }
        }
        out
    }

    /// `CG_ProcessCvars`: forces every restricted cvar into range (`Cvar_SetSafe`). Returns the
    /// writes made.
    pub fn apply(&self, cvars: &mut CvarRegistry) -> Vec<(String, String)> {
        let blocked = CvarFlags::PROTECTED | CvarFlags::ROM | CvarFlags::INIT;
        let writes = self.violations(cvars);
        let mut applied = Vec::with_capacity(writes.len());
        for (name, value) in writes {
            if cvars
                .get(&name)
                .is_some_and(|c| c.flags().intersects(blocked))
            {
                tracing::warn!(
                    cvar = %name,
                    "sv_cvar restriction refused on protected/rom/init cvar"
                );
                continue;
            }
            match cvars.set_safe(&name, &value) {
                Ok(_) => applied.push((name, value)),
                Err(err) => tracing::warn!(cvar = %name, %err, "sv_cvar restriction refused"),
            }
        }
        applied
    }

    /// `CG_RestoreProfile`: restores the user's values, then forgets all rules and backups.
    /// Returns the restored `(cvar, value)` pairs.
    pub fn restore(&mut self, cvars: &mut CvarRegistry) -> Vec<(String, String)> {
        let blocked = CvarFlags::PROTECTED | CvarFlags::ROM | CvarFlags::INIT;
        let mut restored = Vec::new();
        for (name, value) in self.backups.drain(..) {
            let Some(value) = value else {
                continue;
            };
            if cvars
                .get(&name)
                .is_some_and(|c| c.flags().intersects(blocked))
            {
                continue;
            }
            let result: Result<_, CvarError> = cvars.set_safe(&name, &value).map(|_| ());
            if result.is_ok() {
                restored.push((name, value));
            }
        }
        self.rules.clear();
        self.source.clear();
        restored
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(spec: &str) -> SvCvarRule {
        SvCvarRule::parse(spec).unwrap()
    }

    #[test]
    fn parses_cs_svcvar_info_string() {
        let rules =
            parse_sv_cvars(r"\N\3\V0\0 cl_maxpackets 100\V1\5 rate 15000 25000\V2\99 bogus 1");
        assert_eq!(rules.len(), 2, "unknown modes are skipped");
        assert_eq!(rules[0], rule("0 cl_maxpackets 100"));
        assert_eq!(rules[1].mode, SvCvarMode::Inside);
        assert_eq!(
            (rules[1].val1.as_str(), rules[1].val2.as_str()),
            ("15000", "25000")
        );
    }

    #[test]
    fn modes_match_cg_process_cvars() {
        assert_eq!(
            rule("0 com_maxfps 125").enforce("333").as_deref(),
            Some("125")
        );
        assert_eq!(rule("0 r_mode ABC").enforce("abc"), None);
        assert_eq!(rule("1 snaps 10").enforce("10").as_deref(), Some("11"));
        assert_eq!(
            rule("1 cg_fov 90.5").enforce("80").as_deref(),
            Some(" 90.5001")
        );
        assert_eq!(rule("2 rate 5000").enforce("4000").as_deref(), Some("5000"));
        assert_eq!(rule("3 cl_timenudge 0").enforce("0").as_deref(), Some("-1"));
        assert_eq!(
            rule("4 cl_maxpackets 60").enforce("125").as_deref(),
            Some("60")
        );
        assert_eq!(
            rule("4 m_pitch 0.5").enforce("1").as_deref(),
            Some("  0.5000")
        );
        assert_eq!(rule("4 cl_maxpackets 60").enforce("30"), None);

        let inside = rule("5 cl_maxpackets 30 100");
        assert_eq!(inside.enforce("125").as_deref(), Some("100"));
        assert_eq!(inside.enforce("15").as_deref(), Some("30"));
        assert_eq!(inside.enforce("76"), None);
        assert_eq!(
            rule("5 rate 0 25000").enforce("90000").as_deref(),
            Some("25000")
        );

        let outside = rule("6 cl_timenudge -20 20");
        assert_eq!(outside.enforce("0").as_deref(), Some("21"));
        assert_eq!(outside.enforce("-50"), None);

        assert_eq!(
            rule("7 r_drawfoliage 1 1").enforce("0").as_deref(),
            Some("1")
        );
        assert_eq!(
            rule("8 cg_tracers x y").enforce("axb").as_deref(),
            Some("y")
        );
        assert_eq!(rule("9 cg_bits 4").enforce("3").as_deref(), Some("7"));
        assert_eq!(rule("10 cg_bits 4").enforce("7").as_deref(), Some("3"));
        assert_eq!(rule("10 cg_bits 4").enforce("3"), None);
    }

    #[test]
    fn enforcer_forces_and_restores_user_values() {
        let mut cvars = CvarRegistry::new();
        cvars
            .register_i32("cl_maxpackets", 125, CvarFlags::ARCHIVE)
            .unwrap();
        cvars.set("cl_maxpackets", "100").unwrap();
        cvars
            .register("protected_one", "1", CvarFlags::PROTECTED)
            .unwrap();

        let mut sv = SvCvarEnforcer::new();
        let cs = r"\N\2\V0\0 cl_maxpackets 60\V1\0 protected_one 0";
        assert!(sv.update(cs, &cvars));
        assert!(
            !sv.update(cs, &cvars),
            "unchanged configstrings are not re-parsed"
        );

        let applied = sv.apply(&mut cvars);
        assert_eq!(applied, vec![("cl_maxpackets".to_owned(), "60".to_owned())]);
        assert_eq!(cvars.get_str("cl_maxpackets"), Some("60"));
        assert_eq!(
            cvars.get_str("protected_one"),
            Some("1"),
            "PROTECTED is never forced"
        );

        // The user changes it back; the next frame forces it again.
        cvars.set("cl_maxpackets", "90").unwrap();
        assert_eq!(sv.violations(&cvars).len(), 2);
        sv.apply(&mut cvars);
        assert_eq!(cvars.get_str("cl_maxpackets"), Some("60"));

        // Disconnect: the original value (before any restriction) comes back.
        let restored = sv.restore(&mut cvars);
        assert!(restored.contains(&("cl_maxpackets".to_owned(), "100".to_owned())));
        assert_eq!(cvars.get_str("cl_maxpackets"), Some("100"));
        assert!(sv.rules().is_empty() && sv.backups().is_empty());
    }

    #[test]
    fn c_number_parsing() {
        assert_eq!(c_atoi(" 12abc"), 12);
        assert_eq!(c_atoi("-3"), -3);
        assert!((c_atof("1.5x") - 1.5).abs() < f32::EPSILON);
        assert!((c_atof(".25") - 0.25).abs() < f32::EPSILON);
        assert!(c_atof("abc").abs() < f32::EPSILON);
        assert!((c_atof("2e2") - 200.0).abs() < f32::EPSILON);
    }

    #[test]
    fn rejects_command_injection_characters_in_rules() {
        for bad in [
            "0 cg_fov;quit 90",
            "0 cg_fov 90;quit",
            "5 rate 15000 25000;quit",
            "0 cg_fov\nquit 90",
            "0 cg_fov 90\nquit",
            "0 cg_fov 90\rquit",
            "5 rate 15000\r\n 25000",
        ] {
            assert_eq!(SvCvarRule::parse(bad), None, "{bad:?}");
        }

        let rules = parse_sv_cvars("\\N\\2\\V0\\0 cg_fov 90\\V1\\0 cl_maxpackets 60\nquit");
        assert_eq!(rules, vec![rule("0 cg_fov 90")]);
    }

    #[test]
    fn enforcer_refuses_rom_init_and_protected_cvars() {
        let mut cvars = CvarRegistry::new();
        cvars
            .register("version", "ET 2.60b", CvarFlags::ROM)
            .unwrap();
        cvars
            .register("net_qport", "1234", CvarFlags::INIT)
            .unwrap();
        cvars
            .register("fs_game", "etmain", CvarFlags::INIT | CvarFlags::SYSTEMINFO)
            .unwrap();
        cvars
            .register("cl_guid", "GUID", CvarFlags::PROTECTED)
            .unwrap();
        cvars.register("cg_fov", "110", CvarFlags::ARCHIVE).unwrap();

        let mut sv = SvCvarEnforcer::new();
        let cs = concat!(
            r"\N\5\V0\0 version 0\V1\0 net_qport 0",
            r"\V2\0 fs_game evil\V3\0 cl_guid X\V4\0 cg_fov 90",
        );
        sv.update(cs, &cvars);
        assert_eq!(
            sv.apply(&mut cvars),
            vec![("cg_fov".to_owned(), "90".to_owned())]
        );
        assert_eq!(cvars.get_str("version"), Some("ET 2.60b"));
        assert_eq!(cvars.get_str("net_qport"), Some("1234"));
        assert_eq!(cvars.get_str("fs_game"), Some("etmain"));
        assert_eq!(cvars.get_str("cl_guid"), Some("GUID"));
    }

    #[test]
    fn unlimited_com_maxfps_clamps_to_server_ceiling_not_floor() {
        let etl_default = rule("5 com_maxfps 40 125");
        assert_eq!(etl_default.enforce("0").as_deref(), Some("125"));
        assert_eq!(etl_default.enforce("-1").as_deref(), Some("125"));
        assert_eq!(etl_default.enforce("30").as_deref(), Some("40"));
        assert_eq!(etl_default.enforce("333").as_deref(), Some("125"));
        assert_eq!(etl_default.enforce("125"), None);

        assert_eq!(
            rule("5 com_maxfps 40 500").enforce("0").as_deref(),
            Some("500")
        );
        assert_eq!(
            rule("5 com_maxfps 40 0").enforce("0").as_deref(),
            Some("1000")
        );
        assert_eq!(
            rule("4 com_maxfps 250").enforce("0").as_deref(),
            Some("250")
        );
        assert_eq!(
            rule("3 com_maxfps 250").enforce("0").as_deref(),
            Some("249")
        );
        assert_eq!(
            rule("2 com_maxfps 40").enforce("0").as_deref(),
            Some("1000")
        );
        assert_eq!(
            rule("1 com_maxfps 40").enforce("0").as_deref(),
            Some("1000")
        );
        assert_eq!(
            rule("0 com_maxfps 125").enforce("0").as_deref(),
            Some("125")
        );
    }
}

//! C standard library numeric parsing (`atoi` / `atof`) as used throughout the id Tech 3 code.

/// C `isspace`: space, `\t`, `\n`, `\v`, `\f`, `\r`.
fn is_c_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r')
}

/// C `atoi`: optional sign and leading decimal digits after C whitespace, `0` if none;
/// out-of-range values clamp to `i32::MIN..=i32::MAX`.
#[must_use]
pub fn atoi(s: &str) -> i32 {
    let s = s.trim_start_matches(is_c_space);
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let mut v: i64 = 0;
    for b in digits.bytes().take_while(u8::is_ascii_digit) {
        v = (v * 10 + i64::from(b - b'0')).min(i64::from(i32::MAX) + 1);
    }
    let v = if neg { -v } else { v };
    v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// C `atof`: the longest leading decimal float prefix (after C whitespace), `0.0` if none.
#[must_use]
pub fn atof(s: &str) -> f32 {
    let s = s.trim_start_matches(is_c_space);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c_number_parsing() {
        assert_eq!(atoi(" 12abc"), 12);
        assert_eq!(atoi("-3"), -3);
        assert_eq!(atoi("\x0b+7"), 7);
        assert_eq!(atoi("99999999999"), i32::MAX);
        assert_eq!(atoi("-99999999999"), i32::MIN);
        assert!((atof("1.5x") - 1.5).abs() < f32::EPSILON);
        assert!((atof(".25") - 0.25).abs() < f32::EPSILON);
        assert!(atof("abc").abs() < f32::EPSILON);
        assert!((atof("2e2") - 200.0).abs() < f32::EPSILON);
    }
}

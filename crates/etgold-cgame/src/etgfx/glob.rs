//! Case-insensitive `*` / `?` glob matching for `atmosphere { maps ... }`.

/// Matches `name` against `pattern`, ignoring ASCII case.
///
/// `*` matches any run of characters (including none) and `?` matches exactly one character;
/// every other character matches itself. Runs in `O(pattern * name)` worst case without
/// recursion or allocation, so hostile patterns cannot blow the stack.
#[must_use]
pub fn map_glob_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let eq = |a: char, b: char| a == '?' || a.eq_ignore_ascii_case(&b);

    let (mut pi, mut ni) = (0usize, 0usize);
    // Position after the last `*` seen and the name index it is currently matched up to.
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        if pi < p.len() && p[pi] == '*' {
            pi += 1;
            star = Some((pi, ni));
        } else if pi < p.len() && eq(p[pi], n[ni]) {
            pi += 1;
            ni += 1;
        } else if let Some((sp, sn)) = star {
            // Let the last `*` absorb one more character and retry.
            pi = sp;
            ni = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::map_glob_match;

    #[test]
    fn globs() {
        assert!(map_glob_match("*", "oasis"));
        assert!(map_glob_match("*", ""));
        assert!(map_glob_match("Fuel*", "fueldump"));
        assert!(map_glob_match("*dump", "FUELDUMP"));
        assert!(map_glob_match("go?drush", "goldrush"));
        assert!(map_glob_match("*a*b*", "xxaYYbzz"));
        assert!(!map_glob_match("go?drush", "gooldrush"));
        assert!(!map_glob_match("oasis", "oasis2"));
        assert!(!map_glob_match("", "a"));
        assert!(map_glob_match("**", "a"));
        assert!(!map_glob_match("a*b", "aXbX"));
    }
}

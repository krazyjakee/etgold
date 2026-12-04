use super::rules::{KEYWORD_FLAGS, MAX_DIR_FAMILY_PREFIX_LEN, MAX_KEYWORD_LEN, STOCK_DIR_FAMILIES};

#[test]
fn binary_search_tables_are_strictly_sorted_and_bounded() {
    for pair in KEYWORD_FLAGS.windows(2) {
        assert!(
            pair[0].0 < pair[1].0,
            "KEYWORD_FLAGS out of order: {:?} >= {:?}",
            pair[0].0,
            pair[1].0
        );
    }
    for &(kw, flags) in KEYWORD_FLAGS {
        assert!(
            kw.len() <= MAX_KEYWORD_LEN,
            "keyword {kw:?} exceeds MAX_KEYWORD_LEN"
        );
        assert!(
            kw.bytes().all(|b| b.is_ascii_lowercase()),
            "keyword {kw:?} must be ASCII lowercase"
        );
        assert_ne!(flags, 0, "keyword {kw:?} must set at least one flag");
    }

    for pair in STOCK_DIR_FAMILIES.windows(2) {
        assert!(
            pair[0].0 < pair[1].0,
            "STOCK_DIR_FAMILIES out of order: {:?} >= {:?}",
            pair[0].0,
            pair[1].0
        );
    }
    for &(prefix, _) in STOCK_DIR_FAMILIES {
        assert!(
            prefix.len() <= MAX_DIR_FAMILY_PREFIX_LEN,
            "prefix {prefix:?} exceeds MAX_DIR_FAMILY_PREFIX_LEN"
        );
        assert_eq!(
            prefix.bytes().filter(|&b| b == b'/').count(),
            2,
            "prefix {prefix:?} must have exactly two segments"
        );
        assert!(prefix.ends_with('/'));
        assert!(prefix.is_ascii());
    }
}

use super::po::{Field, parse_quoted};
use super::*;

const PO: &str = r#"# German test catalog
msgid ""
msgstr ""
"Content-Type: text/plain; charset=UTF-8\n"
"Plural-Forms: nplurals=2; plural=(n != 1);\n"

#: ui/browser.rs:1
msgid "QUIT TO DESKTOP"
msgstr "ZUM DESKTOP"

msgid "Say \"hi\"\tnow"
msgstr ""
"Sag \"hallo\"\t"
"jetzt\n"

#, fuzzy
msgid "Fuzzy"
msgstr "Unscharf"

msgid "Untranslated"
msgstr ""

msgctxt "menu"
msgid "Back"
msgstr "Zurück"

msgid "%d player"
msgid_plural "%d players"
msgstr[0] "%d Spieler"
msgstr[1] "%d Spielerinnen"
"#;

#[test]
fn po_entries_escapes_and_flags() {
    let c = Catalog::parse("de", PO).unwrap();
    assert_eq!(c.translate("QUIT TO DESKTOP"), Some("ZUM DESKTOP"));
    assert_eq!(
        c.translate("Say \"hi\"\tnow"),
        Some("Sag \"hallo\"\tjetzt\n")
    );
    assert_eq!(c.translate("Fuzzy"), None, "fuzzy entries are skipped");
    assert_eq!(c.translate("Untranslated"), None);
    assert_eq!(
        c.translate("Back"),
        None,
        "context entries need the context"
    );
    let back = c.entries.get("menu\u{4}Back").map(Arc::as_ref);
    assert_eq!(back, Some("Zurück"), "pgettext key");
    assert_eq!(c.len(), 4);
    assert_eq!(unescape_po(r"a\101\\b\x"), "aA\\bx");
}

#[test]
fn po_errors_report_lines() {
    let err = Catalog::parse("x", "msgid \"a\"\nmsgstr unquoted\n").unwrap_err();
    assert_eq!(err.line, 2);
    let err = Catalog::parse("x", "\"orphan\"\n").unwrap_err();
    assert_eq!(err.line, 1);
    assert!(Catalog::parse("x", "msgid \"a\"\n").is_err());
    assert!(Catalog::parse("x", "msgfoo \"a\"\n").is_err());
}

#[test]
fn language_fallbacks() {
    assert!(is_english("en") && is_english("en_GB") && is_english(""));
    assert!(!is_english("de") && !is_english("eng"));
    assert_eq!(
        language_candidates("de_DE.UTF-8"),
        vec!["de_DE.UTF-8", "de"]
    );
    assert_eq!(language_candidates("fr"), vec!["fr"]);
    assert_eq!(language_name("de_AT"), "Deutsch");
    assert_eq!(language_name("xx"), "xx");

    // VFS / home path first, then the base language, then the built-ins.
    let vfs_po = "msgid \"Credits\"\nmsgstr \"Mitwirkende (VFS)\"\n";
    let read = |p: &str| (p == "locale/client/de.po").then(|| vfs_po.to_owned());
    let c = load_catalog("de_DE", read).unwrap();
    assert_eq!(c.translate("Credits"), Some("Mitwirkende (VFS)"));
    let c = load_catalog("fr_FR", |_| None).unwrap();
    assert!(!c.is_empty(), "built-in French catalog");
    assert!(load_catalog("en_US", |_| None).is_none());
    assert!(load_catalog("../../etc", |_| None).is_none());
}

#[test]
fn builtin_catalogs_parse() {
    for (lang, text) in BUILTIN_CATALOGS {
        let c = Catalog::parse(lang, text).unwrap();
        assert!(c.translate("CREDITS").is_some(), "{lang}");
    }
}

#[test]
fn global_lookup_falls_back_to_english() {
    // A msgid no other test uses, so parallel tests can't interfere.
    let key = "i18n-global-test-msgid";
    assert_eq!(tr(key), key);
    assert!(matches!(tr_cow(key), Cow::Borrowed(s) if s == key));
    assert!(matches!(tr_shared(key), TrStr::Borrowed(s) if s == key));
    assert_eq!(substitute("%s of %s (%s)", &["1", "%s"]), "1 of %s (%s)");
}

#[test]
fn tr_cow_tr_shared_and_catalog_generation_track_active_catalog() {
    let _lock = GLOBAL_CATALOG_TEST_LOCK.lock().unwrap();
    struct ResetCatalogGuard;
    impl Drop for ResetCatalogGuard {
        fn drop(&mut self) {
            set_catalog(None);
        }
    }

    let key = "i18n-fast-path-unique-key";
    let miss = "i18n-fast-path-unique-miss";
    let _guard = ResetCatalogGuard;
    set_catalog(None);

    let gen0 = catalog_generation();
    assert!(matches!(tr_cow(key), Cow::Borrowed(s) if s == key));
    assert!(matches!(tr_shared(key), TrStr::Borrowed(s) if s == key));
    assert_eq!(with_tr(key, str::len), key.len());

    let po = format!("msgid \"{key}\"\nmsgstr \"Schnellpfad %s\"\n");
    let cat = Catalog::parse("de", &po).unwrap();
    set_catalog(Some(cat));

    let gen1 = catalog_generation();
    assert!(gen1 > gen0);
    assert!(matches!(tr_cow(key), Cow::Owned(ref s) if s == "Schnellpfad %s"));
    assert!(matches!(tr_cow(miss), Cow::Borrowed(s) if s == miss));
    assert!(matches!(tr_shared(key), TrStr::Shared(ref s) if &**s == "Schnellpfad %s"));
    assert!(matches!(tr_shared(miss), TrStr::Borrowed(s) if s == miss));
    assert_eq!(tr_fmt(key, &["42"]), "Schnellpfad 42");

    set_catalog(None);
    assert!(catalog_generation() > gen1);
    assert!(matches!(tr_cow(key), Cow::Borrowed(s) if s == key));
}

#[test]
fn cl_lang_debug_appends_each_missing_msgid_once() {
    let dir = std::env::temp_dir().join(format!("etgold-langdebug-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut reg = CvarRegistry::new();
    register_i18n_cvars(&mut reg);
    reg.register("fs_homepath", "", CvarFlags::ARCHIVE).unwrap();
    reg.register("fs_game", "etmain", CvarFlags::INIT).unwrap();
    reg.set("fs_homepath", dir.to_str().unwrap()).unwrap();
    assert_eq!(
        missing_translation_log_path(&reg, "de"),
        None,
        "cl_langDebug 0"
    );
    reg.set("cl_langDebug", "1").unwrap();
    assert_eq!(missing_translation_log_path(&reg, "en"), None, "English");
    assert_eq!(missing_translation_log_path(&reg, "../x"), None);
    let path = missing_translation_log_path(&reg, "de").unwrap();
    assert_eq!(path, dir.join("etmain/missing_translations_de.txt"));

    let mut log = MissingTranslationLog::new(path.clone());
    assert!(log.record("QUIT TO DESKTOP").unwrap());
    assert!(!log.record("QUIT TO DESKTOP").unwrap(), "deduplicated");
    assert!(!log.record("").unwrap());
    assert!(log.record("Say \"hi\"").unwrap());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "TRANSLATE(\"QUIT TO DESKTOP\");\nTRANSLATE(\"Say \"hi\"\");\n"
    );
    // A new session appends (`FS_APPEND`).
    assert!(
        MissingTranslationLog::new(path.clone())
            .record("Back")
            .unwrap()
    );
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .ends_with("TRANSLATE(\"Back\");\n")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mod_locale_catalogs_are_ignored_and_lang_cvars_are_protected() {
    let root =
        std::env::temp_dir().join(format!("etgold-i18n-mod-isolation-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (base, home) = (root.join("base"), root.join("home"));
    std::fs::create_dir_all(base.join("etmain/locale/client")).unwrap();
    std::fs::create_dir_all(home.join("etmain/locale/client")).unwrap();
    std::fs::create_dir_all(home.join("jaymod/locale/client")).unwrap();

    std::fs::write(
        home.join("jaymod/locale/client/de.po"),
        "msgid \"CREDITS\"\nmsgstr \"MOD_CREDITS\"\n",
    )
    .unwrap();
    std::fs::write(
        home.join("jaymod/locale/client/zz.po"),
        "msgid \"CREDITS\"\nmsgstr \"MOD_ONLY_LANG\"\n",
    )
    .unwrap();
    std::fs::write(
        base.join("etmain/locale/client/it.po"),
        "msgid \"CREDITS\"\nmsgstr \"Riconoscimenti\"\n",
    )
    .unwrap();

    let vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&base, &home, "jaymod")).unwrap();
    let langs = available_languages(Some(&vfs));
    assert!(langs.iter().any(|l| l == "it"));
    assert!(!langs.iter().any(|l| l == "zz"));

    let mut reg = CvarRegistry::new();
    register_i18n_cvars(&mut reg);
    assert!(
        reg.get("cl_lang")
            .is_some_and(|c| c.flags().contains(CvarFlags::PROTECTED))
    );
    assert!(
        reg.get("cl_langDebug")
            .is_some_and(|c| c.flags().contains(CvarFlags::PROTECTED))
    );
    reg.register("fs_homepath", "", CvarFlags::ARCHIVE).unwrap();
    reg.register("fs_game", "jaymod", CvarFlags::INIT).unwrap();
    reg.set("fs_homepath", home.to_str().unwrap()).unwrap();

    assert_eq!(
        read_base_locale_file(&reg, Some(&vfs), "locale/client/de.po"),
        None
    );
    assert!(
        read_base_locale_file(&reg, Some(&vfs), "locale/client/it.po")
            .is_some_and(|s| s.contains("Riconoscimenti"))
    );

    let _ = std::fs::remove_dir_all(&root);
}

static GLOBAL_CATALOG_TEST_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn plural_rules_and_catalog_lookup() {
    // German/English/Spanish: singular only for 1.
    assert_eq!(plural_index("de", 0), 1);
    assert_eq!(plural_index("de", 1), 0);
    assert_eq!(plural_index("de", 2), 1);
    assert_eq!(plural_index("es", 0), 1);
    assert_eq!(plural_index("es", 1), 0);

    // French: 0 and 1 use form 0, 2+ use form 1.
    assert_eq!(plural_index("fr", 0), 0);
    assert_eq!(plural_index("fr", 1), 0);
    assert_eq!(plural_index("fr", 2), 1);
    assert_eq!(plural_index("fr_FR", 0), 0);

    // Polish: 1 -> 0; 2..=4, 22..=24 -> 1; 0, 5..=21, 25 -> 2.
    assert_eq!(plural_index("pl", 1), 0);
    assert_eq!(plural_index("pl", 2), 1);
    assert_eq!(plural_index("pl", 4), 1);
    assert_eq!(plural_index("pl", 22), 1);
    assert_eq!(plural_index("pl", 0), 2);
    assert_eq!(plural_index("pl", 5), 2);
    assert_eq!(plural_index("pl", 12), 2);
    assert_eq!(plural_index("pl", 14), 2);
    assert_eq!(plural_index("pl", 25), 2);

    // Direct catalog plural lookup (Polish 3 forms).
    let pl_po = r#"
msgid "%s player"
msgid_plural "%s players"
msgstr[0] "%s gracz"
msgstr[1] "%s graczy (2-4)"
msgstr[2] "%s graczy"
"#;
    let pl_cat = Catalog::parse("pl", pl_po).unwrap();
    assert_eq!(
        pl_cat.translate_plural("%s player", "%s players", 1),
        Some("%s gracz")
    );
    assert_eq!(
        pl_cat.translate_plural("%s player", "%s players", 3),
        Some("%s graczy (2-4)")
    );
    assert_eq!(
        pl_cat.translate_plural("%s player", "%s players", 5),
        Some("%s graczy")
    );
    assert_eq!(
        pl_cat.translate_plural("%s player", "wrong plural", 2),
        None
    );

    // Guard against untrusted huge plural indices.
    assert!(
        Catalog::parse(
            "x",
            "msgid \"a\"\nmsgid_plural \"b\"\nmsgstr[999999] \"oom\"\n"
        )
        .is_err()
    );

    // Global `tr_plural`, `tr_plural_fmt`, `tr_n`, `tr_plural_shared` using unique test keys.
    let _lock = GLOBAL_CATALOG_TEST_LOCK.lock().unwrap();
    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            set_catalog(None);
        }
    }
    let _guard = ResetGuard;
    set_catalog(None);

    let sg = "i18n-plural-unique %s map";
    let pl = "i18n-plural-unique %s maps";
    assert_eq!(tr_plural(sg, pl, 1), sg);
    assert_eq!(tr_plural(sg, pl, 0), pl);
    assert_eq!(tr_n(sg, pl, 1), "i18n-plural-unique 1 map");
    assert_eq!(tr_n(sg, pl, 4), "i18n-plural-unique 4 maps");
    assert!(matches!(tr_plural_shared(sg, pl, 1), TrStr::Borrowed(s) if s == sg));
    assert!(matches!(tr_plural_shared(sg, pl, 2), TrStr::Borrowed(s) if s == pl));

    let de_po = format!(
        "msgid \"{sg}\"\nmsgid_plural \"{pl}\"\n\
         msgstr[0] \"%s Karte\"\nmsgstr[1] \"%s Karten\"\n"
    );
    set_catalog(Some(Catalog::parse("de", &de_po).unwrap()));
    assert_eq!(tr_plural(sg, pl, 1), "%s Karte");
    assert_eq!(tr_plural(sg, pl, 0), "%s Karten");
    assert_eq!(tr_n(sg, pl, 1), "1 Karte");
    assert_eq!(tr_n(sg, pl, 3), "3 Karten");
    assert_eq!(tr_plural_fmt(sg, pl, 2, &["2"]), "2 Karten");
    assert!(matches!(
        tr_plural_shared(sg, pl, 2),
        TrStr::Shared(ref s) if &**s == "%s Karten"
    ));
}

fn parse_pot_template(text: &str) -> (HashSet<String>, HashSet<(String, String)>) {
    let mut singular = HashSet::new();
    let mut plural = HashSet::new();
    let mut cur_id: Option<String> = None;
    let mut cur_plural: Option<String> = None;
    let mut field = Field::None;

    let flush = |id: &mut Option<String>,
                 pl: &mut Option<String>,
                 singular: &mut HashSet<String>,
                 plural: &mut HashSet<(String, String)>| {
        let Some(id_val) = id.take() else {
            *pl = None;
            return;
        };
        let pl_val = pl.take();
        if id_val.is_empty() {
            return;
        }
        if let Some(p) = pl_val {
            plural.insert((id_val, p));
        } else {
            singular.insert(id_val);
        }
    };

    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('"') {
            let val = parse_quoted(line, idx + 1).expect("valid quoted pot string");
            match field {
                Field::Id => cur_id.get_or_insert_with(String::new).push_str(&val),
                Field::IdPlural => cur_plural.get_or_insert_with(String::new).push_str(&val),
                _ => {}
            }
            continue;
        }
        let (kw, rest) = line
            .split_once(|c: char| c.is_whitespace())
            .expect("valid pot line");
        let val = parse_quoted(rest, idx + 1).expect("valid pot string");
        match kw {
            "msgid" => {
                flush(&mut cur_id, &mut cur_plural, &mut singular, &mut plural);
                cur_id = Some(val);
                field = Field::Id;
            }
            "msgid_plural" => {
                cur_plural = Some(val);
                field = Field::IdPlural;
            }
            _ => field = Field::None,
        }
    }
    flush(&mut cur_id, &mut cur_plural, &mut singular, &mut plural);
    (singular, plural)
}

#[test]
fn builtin_catalogs_cover_pot_template_completely() {
    const POT: &str = include_str!("../../assets/locale/client/etgold-client.pot");
    let (pot_singular, pot_plural) = parse_pot_template(POT);
    assert!(
        !pot_singular.is_empty(),
        "etgold-client.pot must contain extracted UI keys"
    );
    assert!(
        !pot_plural.is_empty(),
        "etgold-client.pot must contain extracted plural UI keys"
    );

    let expected_all: HashSet<String> = pot_singular
        .iter()
        .cloned()
        .chain(pot_plural.iter().map(|(s, _)| s.clone()))
        .collect();

    for (lang, text) in BUILTIN_CATALOGS {
        let cat = Catalog::parse(lang, text).unwrap_or_else(|e| panic!("{lang}.po: {e}"));
        let actual_keys: HashSet<String> = cat.keys().map(str::to_owned).collect();

        let missing: Vec<&String> = expected_all.difference(&actual_keys).collect();
        assert!(
            missing.is_empty(),
            "{lang}.po is missing {} keys from etgold-client.pot: {missing:?}",
            missing.len()
        );

        let stale: Vec<&String> = actual_keys.difference(&expected_all).collect();
        assert!(
            stale.is_empty(),
            "{lang}.po has {} stale keys not in etgold-client.pot: {stale:?}",
            stale.len()
        );

        let min_forms = if *lang == "pl" { 3 } else { 2 };
        for (sg, pl) in &pot_plural {
            let forms = cat
                .plural_entries()
                .find(|(k, p, _)| k == sg && p == pl)
                .map(|(_, _, f)| f)
                .unwrap_or_else(|| panic!("{lang}.po is missing plural entry ({sg:?}, {pl:?})"));
            assert!(
                forms.len() >= min_forms && forms.iter().take(min_forms).all(|s| !s.is_empty()),
                "{lang}.po plural entry ({sg:?}, {pl:?}) needs {min_forms} non-empty forms, \
                 got {forms:?}"
            );
        }
    }
}

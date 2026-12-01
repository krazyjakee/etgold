use super::*;

#[test]
fn look_sensitivity_conversion_preserves_sign_and_range() {
    let j_neg = look_sens_to_j(2.0, true);
    assert!(j_neg < 0.0);
    assert!((j_to_look_sens(j_neg) - 2.0).abs() < 1e-4);

    let j_pos = look_sens_to_j(1.5, false);
    assert!(j_pos > 0.0);
    assert!((j_to_look_sens(j_pos) - 1.5).abs() < 1e-4);
}

#[test]
fn pad_rebind_and_clear_do_not_disturb_keyboard_binds() {
    let mut binds = KeyBindTable::default_et();
    assert_eq!(binds.get_by_name("SPACE"), Some("+moveup"));
    assert_eq!(pad_key_for_command(&binds, "+moveup"), Some(PadKey::A));

    rebind_pad_command(&mut binds, "+moveup", PadKey::LeftShoulder);
    assert_eq!(
        pad_key_for_command(&binds, "+moveup"),
        Some(PadKey::LeftShoulder)
    );
    assert_eq!(binds.get(InputKey::Pad(PadKey::A)), None);
    assert_eq!(
        binds.get_by_name("SPACE"),
        Some("+moveup"),
        "keyboard jump bind must remain intact"
    );

    clear_pad_command(&mut binds, "+moveup");
    assert_eq!(pad_key_for_command(&binds, "+moveup"), None);
    assert_eq!(binds.get_by_name("SPACE"), Some("+moveup"));
}

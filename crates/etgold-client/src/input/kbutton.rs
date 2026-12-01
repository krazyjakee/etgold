//! `kbutton_t` `+action` buttons (`cl_input.c`) and the `+cmd` / `-cmd` commands a bound key
//! sends (`CL_KeyEvent` / `CL_ParseBinding`).

use etgold_cvar::parser::split_command_text;

/// `kbutton_t` action names that get `+name` / `-name` console commands.
pub const KBUTTON_NAMES: &[&str] = &[
    "forward",
    "back",
    "moveleft",
    "moveright",
    "moveup",
    "movedown",
    "speed",
    "sprint",
    "attack",
    "attack2",
    "zoom",
    "reload",
    "leanleft",
    "leanright",
    "prone",
    "activate",
    "salute",
    "strafe",
    "mlook",
    "left",
    "right",
    "lookup",
    "lookdown",
];

/// One `+action` button held by up to two keys (`kbutton_t` from `cl_input.c`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KButton {
    /// Keys holding the button; `Some("")` is a console-typed `+cmd` with no key argument.
    down: [Option<String>; 2],
    active: bool,
    /// Set on press and cleared after each usercmd so sub-frame taps are never lost.
    was_pressed: bool,
}

impl KButton {
    /// `IN_KeyDown`: `key` is `None` when typed manually at the console.
    pub fn key_down(&mut self, key: Option<&str>) {
        let k = key.unwrap_or("");
        if self.down.iter().any(|d| d.as_deref() == Some(k)) {
            return; // repeating key
        }
        if self.down[0].is_none() {
            self.down[0] = Some(k.to_owned());
        } else if self.down[1].is_none() {
            self.down[1] = Some(k.to_owned());
        } else {
            tracing::debug!("Three keys down for a button!");
            return;
        }
        self.active = true;
        self.was_pressed = true;
    }

    /// `IN_KeyUp`: a release without a key (console-typed) clears the button entirely.
    pub fn key_up(&mut self, key: Option<&str>) {
        let Some(k) = key else {
            self.down = [None, None];
            self.active = false;
            return;
        };
        if self.down[0].as_deref() == Some(k) {
            self.down[0] = None;
        } else if self.down[1].as_deref() == Some(k) {
            self.down[1] = None;
        } else {
            return; // key up without corresponding down (menu pass-through)
        }
        if self.down.iter().all(Option::is_none) {
            self.active = false;
        }
    }

    /// Whether the button is currently held.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active
    }
}

/// Fixed index into [`KButtons`], in [`KBUTTON_NAMES`] order.
#[repr(usize)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KButtonId {
    Forward,
    Back,
    MoveLeft,
    MoveRight,
    MoveUp,
    MoveDown,
    Speed,
    Sprint,
    Attack,
    Attack2,
    Zoom,
    Reload,
    LeanLeft,
    LeanRight,
    Prone,
    Activate,
    Salute,
    Strafe,
    Mlook,
    Left,
    Right,
    Lookup,
    Lookdown,
}

impl KButtonId {
    /// Every id, indexed like [`KBUTTON_NAMES`].
    const ALL: [Self; 23] = [
        Self::Forward,
        Self::Back,
        Self::MoveLeft,
        Self::MoveRight,
        Self::MoveUp,
        Self::MoveDown,
        Self::Speed,
        Self::Sprint,
        Self::Attack,
        Self::Attack2,
        Self::Zoom,
        Self::Reload,
        Self::LeanLeft,
        Self::LeanRight,
        Self::Prone,
        Self::Activate,
        Self::Salute,
        Self::Strafe,
        Self::Mlook,
        Self::Left,
        Self::Right,
        Self::Lookup,
        Self::Lookdown,
    ];

    /// Zero-allocation lookup of a `+action` / `-action` / `action` name.
    #[must_use]
    pub fn from_action(action: &str) -> Option<Self> {
        let name = action.trim_start_matches(['+', '-']);
        KBUTTON_NAMES
            .iter()
            .position(|n| n.eq_ignore_ascii_case(name))
            .map(|i| Self::ALL[i])
    }
}

/// Per-action [`KButton`] table indexed by [`KButtonId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KButtons {
    buttons: [KButton; KButtonId::ALL.len()],
}

impl Default for KButtons {
    fn default() -> Self {
        Self {
            buttons: std::array::from_fn(|_| KButton::default()),
        }
    }
}

impl KButtons {
    /// Handles `+action [key]`.
    pub fn key_down(&mut self, action: &str, key: Option<&str>) {
        if let Some(id) = KButtonId::from_action(action) {
            self.buttons[id as usize].key_down(key);
        }
    }

    /// Handles `-action [key]`.
    pub fn key_up(&mut self, action: &str, key: Option<&str>) {
        if let Some(id) = KButtonId::from_action(action) {
            self.buttons[id as usize].key_up(key);
        }
    }

    /// Whether `id` is currently held.
    #[inline]
    #[must_use]
    pub fn is_active_id(&self, id: KButtonId) -> bool {
        self.buttons[id as usize].is_active()
    }

    /// Whether `id` is held or was pressed since the last usercmd.
    #[inline]
    #[must_use]
    pub fn is_down_this_frame_id(&self, id: KButtonId) -> bool {
        let b = &self.buttons[id as usize];
        b.active || b.was_pressed
    }

    /// `CL_KeyState` without timestamps: `1.0` while held, `0.5` for a tap that was pressed and
    /// released since the last usercmd, else `0.0`.
    #[inline]
    #[must_use]
    pub fn key_state_id(&self, id: KButtonId) -> f32 {
        let b = &self.buttons[id as usize];
        if b.active {
            1.0
        } else if b.was_pressed {
            0.5
        } else {
            0.0
        }
    }

    /// Whether `action` (`"+forward"` or `"forward"`) is currently held.
    #[must_use]
    pub fn is_active(&self, action: &str) -> bool {
        KButtonId::from_action(action).is_some_and(|id| self.is_active_id(id))
    }

    /// Whether any button is held or was tapped since the last usercmd.
    #[must_use]
    pub fn any_down_this_frame(&self) -> bool {
        self.buttons.iter().any(|b| b.active || b.was_pressed)
    }

    /// Releases every button (menus / console opened).
    pub fn clear(&mut self) {
        for b in &mut self.buttons {
            *b = KButton::default();
        }
    }

    /// Clears tap latches once a usercmd has sampled them.
    pub fn clear_was_pressed(&mut self) {
        for b in &mut self.buttons {
            b.was_pressed = false;
        }
    }
}

/// Commands queued when a key bound to `binding` is pressed (`CL_KeyEvent` / `CL_ParseBinding`).
///
/// Every `;`-separated `+cmd` gets the key name appended so its [`KButton`] can tell keys
/// apart; other commands are queued verbatim.
#[must_use]
pub fn bind_press_commands(binding: &str, key_name: &str) -> Vec<String> {
    split_command_text(binding)
        .into_iter()
        .map(|part| {
            let command = strip_trailing_comment(part);
            if command.starts_with('+') {
                format!("{command} \"{key_name}\"")
            } else {
                part.to_owned()
            }
        })
        .collect()
}

/// Commands queued when a key bound to `binding` is released: a `-cmd` for every `+cmd`
/// in the (possibly compound) binding.
#[must_use]
pub fn bind_release_commands(binding: &str, key_name: &str) -> Vec<String> {
    split_command_text(binding)
        .into_iter()
        .filter_map(|part| strip_trailing_comment(part).strip_prefix('+'))
        .map(|rest| format!("-{rest} \"{key_name}\""))
        .collect()
}

/// One command of a binding without a trailing `//` (or unterminated `/*`) comment, so the key
/// name appended to a `+cmd` never lands inside the comment (which `Cmd_TokenizeString` drops,
/// turning a keyed release into one that clears every key holding the button).
fn strip_trailing_comment(part: &str) -> &str {
    let b = part.as_bytes();
    let mut in_quotes = false;
    let mut i = 0;
    while i < b.len() {
        let slash_next = |c: u8| b[i] == b'/' && b.get(i + 1) == Some(&c);
        if b[i] == b'"' {
            in_quotes = !in_quotes;
        } else if !in_quotes && slash_next(b'/') && (i == 0 || b[i - 1] != b':') {
            return part[..i].trim_end();
        } else if !in_quotes && slash_next(b'*') {
            // A closed `/* */` is skipped by the tokenizer; an open one swallows the rest.
            let Some(end) = part[i + 2..].find("*/") else {
                return part[..i].trim_end();
            };
            i += end + 4;
            continue;
        }
        i += 1;
    }
    part
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_names_map_to_their_ids() {
        for (i, name) in KBUTTON_NAMES.iter().enumerate() {
            assert_eq!(KButtonId::from_action(name), Some(KButtonId::ALL[i]));
            assert_eq!(KButtonId::ALL[i] as usize, i);
        }
        assert_eq!(
            KButtonId::from_action("+LeanLeft"),
            Some(KButtonId::LeanLeft)
        );
        assert_eq!(KButtonId::from_action("-mlook"), Some(KButtonId::Mlook));
        assert_eq!(KButtonId::from_action("+scores"), None);
    }

    #[test]
    fn kbutton_two_keys_hold_one_button() {
        // C and CTRL are both bound to `+movedown` by default.
        let mut buttons = KButtons::default();
        buttons.key_down("+movedown", Some("C"));
        buttons.key_down("+movedown", Some("CTRL"));
        buttons.key_up("-movedown", Some("C"));
        assert!(buttons.is_active("+movedown"), "CTRL still holds crouch");
        // Repeats and stray releases do not disturb the held state.
        buttons.key_down("+movedown", Some("CTRL"));
        buttons.key_up("-movedown", Some("X"));
        assert!(buttons.is_active("movedown"));
        buttons.key_up("-movedown", Some("CTRL"));
        assert!(!buttons.is_active("+movedown"));

        // A third key is ignored; a console-typed release clears everything.
        buttons.key_down("+attack", Some("A"));
        buttons.key_down("+attack", Some("B"));
        buttons.key_down("+attack", Some("C"));
        buttons.key_up("-attack", Some("A"));
        buttons.key_up("-attack", Some("B"));
        assert!(!buttons.is_active("+attack"));
        buttons.key_down("+attack", None);
        buttons.key_down("+attack", Some("MOUSE1"));
        buttons.key_up("-attack", None);
        assert!(!buttons.is_active("+attack"));
    }

    #[test]
    fn compound_binds_send_minus_commands_on_release() {
        assert_eq!(
            bind_press_commands("+forward; +sprint; echo go", "W"),
            vec!["+forward \"W\"", "+sprint \"W\"", "echo go"]
        );
        assert_eq!(
            bind_release_commands("+forward; +sprint; echo go", "W"),
            vec!["-forward \"W\"", "-sprint \"W\""]
        );
        // Quoted `;` stays inside its command; down-only binds send nothing on release.
        assert_eq!(
            bind_press_commands("say \"a;b\"", "KP_ENTER"),
            vec!["say \"a;b\""]
        );
        assert!(bind_release_commands("cg_fov 90; echo hi", "X").is_empty());
    }

    #[test]
    fn commented_plus_binds_keep_their_key_name() {
        assert_eq!(
            bind_press_commands("+forward // walk", "W"),
            vec!["+forward \"W\""]
        );
        assert_eq!(
            bind_release_commands("+forward // walk", "W"),
            vec!["-forward \"W\""]
        );
        assert_eq!(
            bind_release_commands("+attack /* fire */; +sprint /* open", "K"),
            vec!["-attack /* fire */ \"K\"", "-sprint \"K\""]
        );
        // `//` inside quotes or after `:` is not a comment.
        assert_eq!(strip_trailing_comment("+vstr \"a//b\""), "+vstr \"a//b\"");
        assert_eq!(strip_trailing_comment("+x http://y"), "+x http://y");
    }
}

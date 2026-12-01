//! `BG_AnimParseAnimScript`: the `COM_ParseExt` tokenizer and script/condition/command parser.

use std::collections::HashMap;

use super::*;
use crate::error::ModelError;

#[derive(Debug, Clone, Copy)]
pub(super) struct Tok<'a> {
    pub(super) text: &'a str,
    pub(super) newline_before: bool,
    line: usize,
}

/// `COM_ParseExt` tokenizer: whitespace separated, `//` / `/* */` comments, quoted strings.
pub(super) fn tokenize(text: &str) -> Vec<Tok<'_>> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut line = 1;
    let mut newline = true;
    while i < b.len() {
        let c = b[i];
        if c == b'\n' {
            line += 1;
            newline = true;
            i += 1;
        } else if c <= b' ' {
            i += 1;
        } else if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                if b[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            i = (i + 2).min(b.len());
        } else {
            let start;
            let end;
            if c == b'"' {
                start = i + 1;
                i += 1;
                while i < b.len() && b[i] != b'"' && b[i] != b'\n' {
                    i += 1;
                }
                end = i;
                if i < b.len() && b[i] == b'"' {
                    i += 1;
                }
            } else {
                start = i;
                while i < b.len() && b[i] > b' ' {
                    i += 1;
                }
                end = i;
            }
            out.push(Tok {
                text: &text[start..end],
                newline_before: newline,
                line,
            });
            newline = false;
        }
    }
    out
}

/// Token cursor with `COM_ParseExt(allowLineBreaks)`, `COM_RestoreParseSession` and
/// `text_p -= strlen(token)` (unget) semantics.
struct Cursor<'a, 't> {
    toks: &'t [Tok<'a>],
    pos: usize,
    nl_consumed: bool,
    saved: (usize, bool),
}

impl<'a> Cursor<'a, '_> {
    fn next(&mut self, allow_line_breaks: bool) -> Option<&'a str> {
        self.saved = (self.pos, self.nl_consumed);
        let tok = self.toks.get(self.pos)?;
        if !allow_line_breaks && tok.newline_before && !self.nl_consumed {
            self.nl_consumed = true;
            return None;
        }
        self.pos += 1;
        self.nl_consumed = false;
        Some(tok.text)
    }

    fn restore(&mut self) {
        (self.pos, self.nl_consumed) = self.saved;
    }

    fn unget(&mut self) {
        self.pos = self.pos.saturating_sub(1);
        self.nl_consumed = true;
    }

    fn line(&self) -> usize {
        self.toks
            .get(self.pos.saturating_sub(1))
            .or_else(|| self.toks.last())
            .map_or(0, |t| t.line)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Defines,
    Animation,
    Canned,
    StateChanges,
    Events,
}

#[derive(Clone, Copy)]
enum Slot {
    Anim(usize, usize),
    Canned(usize),
    Event(usize),
}

fn err(line: usize, message: impl Into<String>) -> ModelError {
    ModelError::ParseText {
        format: "animscript",
        line,
        message: message.into(),
    }
}

impl AnimScript {
    fn empty() -> Self {
        Self {
            anims: vec![vec![Vec::new(); NUM_ANIM_MOVETYPES]; MAX_AISTATES],
            canned: vec![Vec::new(); NUM_ANIM_MOVETYPES],
            events: vec![Vec::new(); NUM_ANIM_EVENTTYPES],
            defines: vec![Vec::new(); NUM_ANIM_CONDITIONS],
            warnings: Vec::new(),
        }
    }

    fn slot_mut(&mut self, slot: Slot) -> &mut Vec<ScriptItem> {
        match slot {
            Slot::Anim(state, mt) => &mut self.anims[state][mt],
            Slot::Canned(mt) => &mut self.canned[mt],
            Slot::Event(ev) => &mut self.events[ev],
        }
    }

    /// Parse a script (`BG_AnimParseAnimScript`). Animation references are resolved against
    /// `animations`, whose `movetype` bits and firing flags are updated exactly like the C code.
    pub fn parse(text: &str, animations: &mut CharacterAnimations) -> Result<Self, ModelError> {
        let toks = tokenize(text);
        let mut p = Cursor {
            toks: &toks,
            pos: 0,
            nl_consumed: false,
            saved: (0, false),
        };
        let mut script = Self::empty();
        let mut mode = Mode::Defines;
        let mut weapon_defines_dirty = false;
        let mut indexes: [i32; 3] = [-1; 3];
        let mut indent = 0usize;
        let mut current: Option<Slot> = None;
        let mut current_item: Option<(Slot, usize)> = None;
        let mut parse_movetype = movetype::UNUSED;
        let mut parse_event: Option<usize> = None;

        let num_anims = animations.animations.len();
        let mut anim_index_map: HashMap<&str, usize> = HashMap::with_capacity(num_anims);
        for (idx, anim) in animations.animations.iter().enumerate() {
            anim_index_map.entry(anim.name.as_str()).or_insert(idx);
        }
        let mut movetype_updates = vec![0u32; num_anims];
        let mut firing_updates = vec![false; num_anims];

        loop {
            let Some(token) = p.next(true) else {
                if indent != 0 {
                    return Err(err(p.line(), "unexpected end of file"));
                }
                break;
            };
            if let Some(m) = index_for(token, &PARSE_MODES) {
                if indent != 0 {
                    return Err(err(p.line(), format!("unexpected '{token}'")));
                }
                let next_mode = [
                    Mode::Defines,
                    Mode::Animation,
                    Mode::Canned,
                    Mode::StateChanges,
                    Mode::Events,
                ][m];
                if mode == Mode::Defines && next_mode != Mode::Defines && weapon_defines_dirty {
                    script.defines[cond::ENEMY_WEAPON] = script.defines[cond::WEAPON].clone();
                    weapon_defines_dirty = false;
                }
                mode = next_mode;
                parse_movetype = movetype::UNUSED;
                parse_event = None;
                continue;
            }
            match mode {
                Mode::StateChanges => {}
                Mode::Defines => {
                    if !token.eq_ignore_ascii_case("set") {
                        continue;
                    }
                    let line = p.line();
                    let ty = p
                        .next(false)
                        .ok_or_else(|| err(line, "expected condition type string"))?;
                    let ty = index_for(ty, &CONDITION_NAMES)
                        .ok_or_else(|| err(line, format!("unknown condition '{ty}'")))?;
                    let name = p
                        .next(false)
                        .ok_or_else(|| err(line, "expected condition define string"))?
                        .to_owned();
                    match p.next(false) {
                        Some("=") => {}
                        Some(other) => {
                            return Err(err(line, format!("expected '=', found '{other}'")));
                        }
                        None => return Err(err(line, "expected '=', found end of line")),
                    }
                    if ty == cond::ENEMY_WEAPON && weapon_defines_dirty {
                        script.defines[cond::ENEMY_WEAPON] = script.defines[cond::WEAPON].clone();
                        weapon_defines_dirty = false;
                    }
                    let bits = script.parse_condition_bits(&mut p, ty)?;
                    script.defines[ty].push((name, bits));
                    if ty == cond::WEAPON {
                        weapon_defines_dirty = true;
                    }
                }
                Mode::Animation | Mode::Canned | Mode::Events => {
                    let events = mode == Mode::Events;
                    let max_indent = if events { 2 } else { 3 };
                    if token == "{" {
                        if indent >= max_indent || indexes[indent] < 0 {
                            return Err(err(p.line(), "unexpected '{'"));
                        }
                        indent += 1;
                    } else if token == "}" {
                        if indent == 0 {
                            return Err(err(p.line(), "unexpected '}'"));
                        }
                        indent -= 1;
                        if (events && indent == 0) || (!events && indent == 1) {
                            current = None;
                        }
                        indexes[indent] = -1;
                    } else if events && indent == 0 && indexes[0] < 0 {
                        let ev = index_for(token, &EVENT_NAMES)
                            .ok_or_else(|| err(p.line(), format!("unknown event '{token}'")))?;
                        indexes[0] = ev as i32;
                        let slot = Slot::Event(ev);
                        script.slot_mut(slot).clear();
                        current = Some(slot);
                        parse_event = Some(ev);
                    } else if !events && indent == 0 && indexes[0] < 0 {
                        if !token.eq_ignore_ascii_case("state") {
                            return Err(err(p.line(), "expected 'state'"));
                        }
                        let line = p.line();
                        let st = p
                            .next(false)
                            .ok_or_else(|| err(line, "expected state type"))?;
                        indexes[0] = index_for(st, &AI_STATE_NAMES)
                            .ok_or_else(|| err(line, format!("unknown state '{st}'")))?
                            as i32;
                        if p.next(true) != Some("{") {
                            return Err(err(line, "expected '{'"));
                        }
                        indent += 1;
                    } else if !events && indent == 1 && indexes[1] < 0 {
                        let mt = index_for(token, &MOVETYPE_NAMES)
                            .ok_or_else(|| err(p.line(), format!("unknown movetype '{token}'")))?;
                        indexes[1] = mt as i32;
                        let slot = if mode == Mode::Animation {
                            parse_movetype = mt;
                            Slot::Anim(indexes[0] as usize, mt)
                        } else {
                            Slot::Canned(mt)
                        };
                        script.slot_mut(slot).clear();
                        current = Some(slot);
                    } else if indent == max_indent - 1 && indexes[indent] < 0 {
                        p.unget();
                        let line = p.line();
                        let item = script.parse_conditions(&mut p)?;
                        indexes[indent] = 1;
                        let slot =
                            current.ok_or_else(|| err(line, "condition outside a script"))?;
                        let list = script.slot_mut(slot);
                        list.push(item);
                        current_item = Some((slot, list.len() - 1));
                    } else if indent == max_indent {
                        p.unget();
                        let line = p.line();
                        let (slot, idx) =
                            current_item.ok_or_else(|| err(line, "command outside an item"))?;
                        let mut item = std::mem::take(&mut script.slot_mut(slot)[idx]);
                        let res = parse_commands(
                            &mut p,
                            &mut item,
                            animations,
                            &anim_index_map,
                            &mut movetype_updates,
                            &mut firing_updates,
                            parse_movetype,
                            parse_event,
                        );
                        script.slot_mut(slot)[idx] = item;
                        res?;
                    } else {
                        return Err(err(p.line(), format!("unexpected '{token}'")));
                    }
                }
            }
        }
        if weapon_defines_dirty {
            script.defines[cond::ENEMY_WEAPON] = script.defines[cond::WEAPON].clone();
        }
        drop(anim_index_map);
        for (idx, anim) in animations.animations.iter_mut().enumerate() {
            anim.movetype |= movetype_updates[idx];
            if firing_updates[idx] {
                anim.flags |= ANIMFL_FIRINGANIM;
                anim.initial_lerp = 40;
            }
        }
        Ok(script)
    }

    /// `BG_ParseConditions`.
    fn parse_conditions(&mut self, p: &mut Cursor<'_, '_>) -> Result<ScriptItem, ModelError> {
        let mut item = ScriptItem::default();
        let line = p.line();
        while let Some(mut token) = p.next(false) {
            if token.eq_ignore_ascii_case("default") {
                return Ok(item);
            }
            let negative = token.eq_ignore_ascii_case("NOT") || token.eq_ignore_ascii_case("MINUS");
            if negative {
                let Some(t) = p.next(false) else {
                    break;
                };
                token = t;
            }
            let name = token.strip_suffix(',').unwrap_or(token);
            let index = index_for(name, &CONDITION_NAMES)
                .ok_or_else(|| err(p.line(), format!("unknown condition '{token}'")))?;
            let value = match condition_table(index) {
                (CondType::BitFlags, _) => self.parse_condition_bits(p, index)?,
                (CondType::Value, ValueTable::Strings(table)) => {
                    let t = p.next(false).ok_or_else(|| {
                        err(p.line(), "expected condition value, found end of line")
                    })?;
                    let t = t.strip_suffix(',').unwrap_or(t);
                    index_for(t, table)
                        .ok_or_else(|| err(p.line(), format!("unknown condition value '{t}'")))?
                        as u64
                }
                (CondType::Value, _) => 1,
            };
            item.conditions.push(ScriptCondition {
                index,
                value,
                negative,
            });
        }
        if item.conditions.is_empty() {
            return Err(err(line, "no conditions found"));
        }
        Ok(item)
    }

    /// `BG_ParseConditionBits`: `a AND b MINUS c` up to a `,` or end of line.
    fn parse_condition_bits(
        &mut self,
        p: &mut Cursor<'_, '_>,
        cond_index: usize,
    ) -> Result<u64, ModelError> {
        let mut result = 0u64;
        let mut current = String::new();
        let mut minus = false;
        let mut end = false;
        while !end {
            let mut token = match p.next(false) {
                Some(t) => t,
                None => {
                    p.restore();
                    end = true;
                    if current.is_empty() {
                        break;
                    }
                    ""
                }
            };
            if token == "," {
                end = true;
            }
            if token.eq_ignore_ascii_case("none") {
                result |= 1;
                continue;
            }
            if token.eq_ignore_ascii_case("none,") {
                result |= 1;
                end = true;
                continue;
            }
            if token.eq_ignore_ascii_case("NOT") {
                token = "MINUS";
            }
            let is_op = token.eq_ignore_ascii_case("AND") || token.eq_ignore_ascii_case("MINUS");
            if !end && !is_op {
                if let Some(stripped) = token.strip_suffix(',') {
                    end = true;
                    token = stripped;
                }
                if !current.is_empty() {
                    current.push(' ');
                }
                current.push_str(token);
            }
            if is_op || end {
                if current.is_empty() {
                    if end {
                        return Err(err(p.line(), "unexpected end of condition"));
                    }
                    if token.eq_ignore_ascii_case("MINUS") {
                        minus = true;
                        continue;
                    }
                    return Err(err(p.line(), format!("unexpected '{token}'")));
                }
                let temp = self.resolve_condition_bits(&current, cond_index, p.line())?;
                if minus {
                    result &= !temp;
                } else {
                    result |= temp;
                }
                current.clear();
                if token.eq_ignore_ascii_case("MINUS") {
                    minus = true;
                }
            }
        }
        Ok(result)
    }

    fn resolve_condition_bits(
        &mut self,
        name: &str,
        cond_index: usize,
        line: usize,
    ) -> Result<u64, ModelError> {
        if name.eq_ignore_ascii_case("all") {
            return Ok(!0);
        }
        if let Some((_, bits)) = self.defines[cond_index]
            .iter()
            .find(|(d, _)| d.eq_ignore_ascii_case(name))
        {
            return Ok(*bits);
        }
        let found = match condition_table(cond_index).1 {
            ValueTable::Weapons => {
                let idx = index_for(name, &WEAPON_PICKUP_NAMES);
                if idx.is_none() {
                    // Weapon tables differ between etmain and legacy builds; keep going.
                    self.warnings
                        .push(format!("line {line}: unknown weapon '{name}'"));
                    return Ok(0);
                }
                idx
            }
            ValueTable::Strings(table) => index_for(name, table),
            ValueTable::None => None,
        };
        let idx = found.ok_or_else(|| err(line, format!("unknown token '{name}'")))?;
        Ok(if idx < 64 { 1u64 << idx } else { 0 })
    }
}

fn lookup_anim_index(
    map: &HashMap<&str, usize>,
    animations: &CharacterAnimations,
    name: &str,
) -> Option<usize> {
    if let Some(&idx) = map.get(name) {
        return Some(idx);
    }
    if name.len() <= 128 {
        let mut buf = [0u8; 128];
        for (dst, &src) in buf.iter_mut().zip(name.as_bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        if let Ok(lower) = std::str::from_utf8(&buf[..name.len()])
            && let Some(&idx) = map.get(lower)
        {
            return Some(idx);
        }
    }
    animations.index_of(name)
}

/// `BG_ParseCommands`.
#[allow(clippy::too_many_arguments)]
fn parse_commands(
    p: &mut Cursor<'_, '_>,
    item: &mut ScriptItem,
    animations: &CharacterAnimations,
    anim_index_map: &HashMap<&str, usize>,
    movetype_updates: &mut [u32],
    firing_updates: &mut [bool],
    parse_movetype: usize,
    parse_event: Option<usize>,
) -> Result<(), ModelError> {
    let mut part = 0usize;
    while let Some(token) = p.next(part < 1) {
        if token == "}" {
            p.unget();
            break;
        }
        if part == 0 {
            if item.commands.len() >= MAX_ANIMSCRIPT_ANIMCOMMANDS {
                return Err(err(
                    p.line(),
                    format!(
                        "exceeded maximum number of animations ({MAX_ANIMSCRIPT_ANIMCOMMANDS})"
                    ),
                ));
            }
            item.commands.push(ScriptCommand::default());
        }
        if token.eq_ignore_ascii_case("NOOP") {
            continue;
        }
        let cmd_idx = item.commands.len() - 1;
        let body = match index_for(token, &BODY_PART_NAMES) {
            Some(1) => Some(BodyPart::Legs),
            Some(2) => Some(BodyPart::Torso),
            Some(3) => Some(BodyPart::Both),
            _ => None,
        };
        if let Some(body) = body {
            let line = p.line();
            let anim_name = p
                .next(false)
                .ok_or_else(|| err(line, "expected animation"))?;
            let anim_index = lookup_anim_index(anim_index_map, animations, anim_name)
                .ok_or_else(|| err(line, format!("unknown animation '{anim_name}'")))?;
            if parse_movetype != movetype::UNUSED && body != BodyPart::Torso {
                movetype_updates[anim_index] |= 1 << parse_movetype;
            }
            if matches!(
                parse_event,
                Some(event::FIREWEAPON | event::FIREWEAPONPRONE)
            ) {
                firing_updates[anim_index] = true;
            }
            let mut duration = animations.animations[anim_index].duration;
            match p.next(false) {
                Some(t) if t.eq_ignore_ascii_case("duration") => {
                    let v = p
                        .next(false)
                        .ok_or_else(|| err(line, "expected duration value"))?;
                    duration = v.parse::<i32>().unwrap_or(0);
                }
                _ => p.restore(),
            }
            if let Some(slot) = item.commands[cmd_idx].parts.get_mut(part.min(1)) {
                *slot = Some(ScriptAnimPart {
                    body_part: body,
                    anim_index,
                    duration,
                });
            }
            if body != BodyPart::Both {
                let was = part;
                part += 1;
                if was < 1 {
                    continue;
                }
            }
        } else {
            p.unget();
        }
        // optional parameters (sounds)
        while let Some(t) = p.next(false) {
            if t.eq_ignore_ascii_case("sound") {
                let line = p.line();
                let s = p.next(false).ok_or_else(|| err(line, "expected sound"))?;
                if s.contains(".wav") {
                    return Err(err(line, "wav files not supported, only sound scripts"));
                }
                item.commands[cmd_idx].sound = Some(s.to_owned());
            } else {
                return Err(err(p.line(), format!("unknown parameter '{t}'")));
            }
        }
        part = 0;
    }
    Ok(())
}

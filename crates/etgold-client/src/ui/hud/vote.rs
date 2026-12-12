//! Live callvote panel, anchored above the kill feed.

use bevy::prelude::*;
use bevy::text::LineBreak;

use crate::i18n::{catalog_generation, tr};
use crate::input::{ControllerGlyphStyle, InputKey, KeyBindTable, PadKey};
use crate::ui::controller_nav::PadHints;
use crate::ui::state::HudViewModel;
use crate::ui::theme::{ACCENT_GOLD, ACCENT_URGENT, BG_DARK, TEXT_PARCHMENT};

use super::{HudFontPx, format_clock};

#[derive(Component, Clone, Copy, PartialEq)]
pub(in crate::ui) enum VoteText {
    Heading,
    Clock,
    Proposal,
    Key(bool),
    Label(bool),
    Count(bool),
}

#[derive(Component)]
pub(in crate::ui) struct VoteChoice(bool);

fn label(part: VoteText, size: f32) -> impl Bundle {
    let layout = match part {
        VoteText::Proposal => TextLayout::linebreak(LineBreak::WordOrCharacter),
        _ => TextLayout::no_wrap(),
    };
    (
        part,
        HudFontPx(size),
        Text::default(),
        TextFont::from_font_size(FontSize::Px(size)),
        TextColor(TEXT_PARCHMENT),
        layout,
    )
}

pub(super) fn spawn_vote(slot: &mut ChildSpawnerCommands<'_>) {
    // Keep the stock votetext anchor and grow upwards when the proposal wraps.
    slot.spawn((
        Node {
            position_type: PositionType::Absolute,
            bottom: px(0),
            left: px(0),
            width: percent(70),
            flex_direction: FlexDirection::Column,
            border: UiRect::left(percent(0.7)),
            padding: UiRect::percent(2.0, 2.0, 1.3, 1.6),
            overflow: Overflow::clip(),
            ..default()
        },
        BorderColor::all(ACCENT_GOLD),
        BackgroundColor(BG_DARK.with_alpha(0.9)),
    ))
    .with_children(|panel| {
        panel
            .spawn(Node {
                justify_content: JustifyContent::SpaceBetween,
                align_items: AlignItems::Center,
                ..default()
            })
            .with_children(|header| {
                header.spawn(label(VoteText::Heading, 8.0));
                header.spawn(label(VoteText::Clock, 8.5));
            });
        panel.spawn((
            label(VoteText::Proposal, 9.5),
            Node {
                width: percent(100),
                margin: UiRect::percent(0.0, 0.0, 1.0, 2.5),
                ..default()
            },
        ));
        panel
            .spawn(Node {
                column_gap: percent(2),
                ..default()
            })
            .with_children(|row| {
                for yes in [true, false] {
                    row.spawn((
                        VoteChoice(yes),
                        Node {
                            width: percent(49),
                            padding: UiRect::percent(2.0, 2.0, 1.0, 1.0),
                            column_gap: percent(6),
                            align_items: AlignItems::Center,
                            flex_wrap: FlexWrap::Wrap,
                            overflow: Overflow::clip(),
                            ..default()
                        },
                        BackgroundColor::default(),
                    ))
                    .with_children(|choice| {
                        choice.spawn((
                            label(VoteText::Key(yes), 7.5),
                            BackgroundColor(TEXT_PARCHMENT),
                        ));
                        choice.spawn(label(VoteText::Label(yes), 8.0));
                        choice.spawn((
                            label(VoteText::Count(yes), 9.0),
                            Node {
                                margin: UiRect::left(Val::Auto),
                                ..default()
                            },
                        ));
                    });
                }
            });
    });
}

#[derive(PartialEq)]
pub(in crate::ui) struct VoteState {
    seconds: u32,
    yes: u32,
    no: u32,
    voted: Option<bool>,
    pad: Option<ControllerGlyphStyle>,
    bindings: Option<u64>,
    language: u64,
}

impl VoteState {
    fn heading(&self) -> String {
        match (self.voted, self.pad) {
            (Some(true), _) => tr("VOTED YES"),
            (Some(false), _) => tr("VOTED NO"),
            (None, Some(style)) => {
                format!("[{}]  {}", style.short_label(PadKey::Start), tr("VOTE"))
            }
            (None, None) => tr("VOTE"),
        }
    }

    fn key(&self, yes: bool, binds: Option<&KeyBindTable>) -> Option<&'static str> {
        if self.voted.is_some() || self.pad.is_some() {
            return None;
        }
        let Some(binds) = binds else {
            return Some(if yes { "F1" } else { "F2" });
        };
        binds
            .key_for_command(if yes { "vote yes" } else { "vote no" })
            .map(InputKey::to_quake_name)
    }
}

pub(in crate::ui) fn update_vote_system(
    hud: Res<HudViewModel>,
    hints: PadHints,
    binds: Option<Res<KeyBindTable>>,
    mut last: Local<Option<(VoteState, String)>>,
    mut texts: Query<(&VoteText, &mut Text, &mut TextColor, &mut Node)>,
    mut choices: Query<(&VoteChoice, &mut BackgroundColor)>,
) {
    let Some(vote) = &hud.active_vote else {
        *last = None;
        return;
    };
    let state = VoteState {
        seconds: vote.time_left_secs.ceil() as u32,
        yes: vote.yes_votes,
        no: vote.no_votes,
        voted: vote.local_voted,
        pad: hints.style(),
        bindings: binds.as_deref().map(KeyBindTable::generation),
        language: catalog_generation(),
    };
    if let Some((old, description)) = last.as_ref()
        && old == &state
        && description == &vote.description
    {
        return;
    }

    let choice_color = |yes| {
        if state.voted == Some(yes) {
            BG_DARK
        } else {
            TEXT_PARCHMENT
        }
    };
    for (part, mut text, mut color, mut node) in &mut texts {
        let (value, ink) = match *part {
            VoteText::Heading => (state.heading(), ACCENT_GOLD),
            VoteText::Clock => {
                let ink = if state.seconds <= 5 {
                    ACCENT_URGENT
                } else {
                    TEXT_PARCHMENT
                };
                (format_clock(state.seconds), ink)
            }
            VoteText::Proposal => {
                // Server text cannot inject rows or push the panel arbitrarily far up.
                if last.as_ref().is_some_and(|(_, s)| s == &vote.description) {
                    continue;
                }
                let plain = etgold_cvar::strip_colors(&vote.description);
                let line = plain.split_whitespace().collect::<Vec<_>>().join(" ");
                (
                    crate::ui::compass::truncate_caption(&line, 96),
                    Color::WHITE,
                )
            }
            VoteText::Key(yes) => {
                let Some(key) = state.key(yes, binds.as_deref()) else {
                    node.display = Display::None;
                    continue;
                };
                node.display = Display::Flex;
                (format!(" {key} "), BG_DARK)
            }
            VoteText::Label(yes) => (if yes { tr("YES") } else { tr("NO") }, choice_color(yes)),
            VoteText::Count(yes) => {
                let count = if yes { state.yes } else { state.no };
                (count.to_string(), choice_color(yes))
            }
        };
        text.set_if_neq(Text::new(value));
        color.set_if_neq(TextColor(ink));
    }
    for (choice, mut bg) in &mut choices {
        bg.set_if_neq(BackgroundColor(if state.voted == Some(choice.0) {
            ACCENT_GOLD
        } else {
            Color::WHITE.with_alpha(0.09)
        }));
    }
    *last = Some((state, vote.description.clone()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::GamepadTelemetry;
    use crate::ui::state::ActiveVote;

    #[test]
    fn prompts_follow_input_then_give_way_to_the_local_ballot() {
        let mut app = App::new();
        app.insert_resource(HudViewModel {
            active_vote: Some(ActiveVote {
                description: "^3Change campaign to\n  cmpgn_centraleurope".to_owned(),
                yes_votes: 0,
                no_votes: 2,
                time_left_secs: 21.2,
                local_voted: None,
            }),
            ..default()
        })
        .init_resource::<KeyBindTable>()
        .init_resource::<GamepadTelemetry>()
        .add_systems(Startup, |mut commands: Commands| {
            commands.spawn(Node::default()).with_children(spawn_vote);
        })
        .add_systems(Update, update_vote_system);
        app.update();

        let mut fields = app.world_mut().query::<(&VoteText, &Text, &Node)>();
        let mut visible = |world: &World, part| {
            fields
                .iter(world)
                .find(|(kind, _, node)| **kind == part && node.display != Display::None)
                .map(|(_, text, _)| text.0.trim().to_owned())
        };
        assert_eq!(
            visible(app.world(), VoteText::Clock).as_deref(),
            Some("00:22")
        );
        assert_eq!(
            visible(app.world(), VoteText::Proposal).as_deref(),
            Some("Change campaign to cmpgn_centraleurope")
        );
        assert_eq!(
            visible(app.world(), VoteText::Key(true)).as_deref(),
            Some("F1")
        );

        let mut binds = app.world_mut().resource_mut::<KeyBindTable>();
        binds.unbind(InputKey::Key(KeyCode::F1));
        binds.bind(InputKey::Key(KeyCode::KeyY), "vote yes");
        app.update();
        assert_eq!(
            visible(app.world(), VoteText::Key(true)).as_deref(),
            Some("Y")
        );

        app.world_mut()
            .resource_mut::<GamepadTelemetry>()
            .last_input_was_gamepad = true;
        app.update();
        assert!(visible(app.world(), VoteText::Key(true)).is_none());
        assert!(
            visible(app.world(), VoteText::Heading)
                .unwrap()
                .contains("[MENU]")
        );

        app.world_mut()
            .resource_mut::<GamepadTelemetry>()
            .last_input_was_gamepad = false;
        let mut hud = app.world_mut().resource_mut::<HudViewModel>();
        let vote = hud.active_vote.as_mut().unwrap();
        vote.local_voted = Some(true);
        vote.time_left_secs = 0.2;
        app.update();
        assert_eq!(
            visible(app.world(), VoteText::Heading),
            Some(tr("VOTED YES"))
        );
        assert_eq!(
            visible(app.world(), VoteText::Clock).as_deref(),
            Some("00:01")
        );
        assert_eq!(
            visible(app.world(), VoteText::Count(true)).as_deref(),
            Some("0")
        );
        assert_eq!(
            visible(app.world(), VoteText::Count(false)).as_deref(),
            Some("2")
        );
        for yes in [true, false] {
            assert!(visible(app.world(), VoteText::Key(yes)).is_none());
        }
        let mut choices = app.world_mut().query::<(&VoteChoice, &BackgroundColor)>();
        let highlighted: Vec<_> = choices
            .iter(app.world())
            .filter_map(|(choice, bg)| (bg.0 == ACCENT_GOLD).then_some(choice.0))
            .collect();
        assert_eq!(highlighted, [true]);
    }
}

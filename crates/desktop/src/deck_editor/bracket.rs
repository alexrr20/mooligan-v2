//! The bracket picked for a Commander deck, or else the one it's likely in, and
//! what puts it there.

use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, ElementId, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    div, px,
};
use scrollrack_core::bracket::{self, Bracket, Estimate, Finding, Kind};
use scrollrack_core::date;
use scrollrack_core::decks::Deck;

use super::{DeckEditor, Pane};
use crate::combos::Combos;
use crate::dialogs;
use crate::ui;

const TOOLTIP_WIDTH: f32 = 300.;
/// Cards or combos named in a tooltip.
const MAX_NAMED: usize = 16;
const NO_COMBOS: &str = "Get combos to count two-card ones too";

/// How much of it to show.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Room {
    /// Only the bracket, in one line.
    Line,
    /// Its pace as well.
    Bracket,
    /// And what puts the deck there.
    Everything,
}

impl DeckEditor {
    /// `None` for decks brackets aren't for, and without anything to go by. A
    /// picked one shows even if there's no estimate. What there's no `room`
    /// for is in a tooltip.
    pub(super) fn render_bracket(
        &self,
        deck: &Deck,
        room: Room,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // One picked before the format changed is for when it changes back.
        if deck.format.as_deref().is_some_and(|f| f != "commander") {
            return None;
        }
        let picked = deck.bracket;
        let (estimate, error) = match &self.bracket {
            Ok(estimate) => (estimate.as_ref(), None),
            Err(e) => (None, Some(format!("Couldn't estimate it: {e}"))),
        };
        let bracket = picked.or(estimate.map(|e| e.bracket));
        if bracket.is_none() && error.is_none() {
            return None;
        }
        let findings = estimate.map_or(&[][..], |e| &e.found);
        // If there's somewhere to get them from.
        let no_combos = estimate.is_some_and(|e| !e.combos_known) && Combos::global(cx).is_some();
        let everything = room == Room::Everything;
        let mut hidden = Vec::new();
        if !everything {
            hidden.extend(findings.iter().map(Finding::title));
            hidden.extend(no_combos.then(|| NO_COMBOS.to_string()));
        }
        let picker = (self.editable())
            .then(|| render_picker(picked, estimate.map(|e| e.bracket), cx).into_any_element());
        let section = v_flex().id("deck-bracket").gap_2();
        if let (Room::Line, Some(bracket)) = (room, bracket) {
            hidden.insert(0, bracket.pace().to_string());
            hidden.extend(error);
            let line = h_flex()
                .gap_2()
                .child(headline(bracket, picked, estimate, room, hidden, cx))
                .children(picker);
            return Some(section.child(line).test_support().into_any_element());
        }
        let found: Vec<AnyElement> = (findings.iter())
            .map(|finding| self.render_finding(finding, picked, cx))
            .collect();
        let section = section
            .child(
                h_flex()
                    .justify_between()
                    .child(ui::section_title(
                        match (picked, estimate) {
                            (None, Some(_)) => "Bracket · Estimate",
                            _ => "Bracket",
                        },
                        cx,
                    ))
                    .children(picker),
            )
            .children(bracket.map(|bracket| headline(bracket, picked, estimate, room, hidden, cx)))
            .children(error.map(|error| ui::muted(error, cx)))
            .when(everything, |section| {
                section
                    .when(!found.is_empty(), |s| {
                        s.child(v_flex().gap(px(2.)).children(found))
                    })
                    .when(no_combos, |s| s.child(self.render_no_pairs(cx)))
            })
            .test_support();
        Some(section.into_any_element())
    }

    /// How many there are of something, and the bracket it takes. The cards
    /// are in a tooltip, and the combos a click away.
    fn render_finding(
        &self,
        finding: &Finding,
        picked: Option<Bracket>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let color = match picked.is_some_and(|picked| finding.too_much_for(picked)) {
            true => cx.theme().warning,
            false => cx.theme().muted_foreground,
        };
        let least = match finding.least {
            // As good as any: see `bracket`.
            Bracket::Exhibition | Bracket::Battlecruiser => None,
            Bracket::Unlimited => Some("5".to_string()),
            least => Some(format!("{}+", least.number())),
        };
        let what = finding.what.clone();
        h_flex()
            .id(match finding.kind {
                Kind::GameChangers => "bracket-game-changers",
                Kind::FastMana => "bracket-fast-mana",
                Kind::ExtraTurns => "bracket-extra-turns",
                Kind::Combos => "bracket-combos",
                Kind::LandDenial => "bracket-land-denial",
            })
            .justify_between()
            .gap_2()
            .text_xs()
            .child(Label::new(finding.title()))
            .children(least.map(|least| Label::new(least).text_color(color)))
            .tooltip(move |window, cx| {
                let what = what.clone();
                Tooltip::element(move |_, _| names(&what))
                    .p_3()
                    .build(window, cx)
            })
            .when(finding.kind == Kind::Combos, |row| {
                row.cursor_pointer().hover(|s| s.underline()).on_click(
                    cx.listener(|this, _, window, cx| this.set_pane(Pane::Combos, window, cx)),
                )
            })
            .test_support()
            .into_any_element()
    }

    /// Two-card combos count too, but there are none to compare with yet.
    fn render_no_pairs(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("bracket-no-combos")
            .cursor_pointer()
            .hover(|s| s.underline())
            .on_click(cx.listener(|this, _, window, cx| this.set_pane(Pane::Combos, window, cx)))
            .child(ui::muted(NO_COMBOS, cx))
            .test_support()
            .into_any_element()
    }

    /// Say what bracket the deck is, or with `None` leave it to the estimate.
    /// It asks first if the cards are too much for it.
    fn pick_bracket(
        &mut self,
        picked: Option<Bracket>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let over = match (picked, &self.bracket) {
            (Some(picked), Ok(Some(estimate))) => {
                let over = estimate.too_much_for(picked);
                (!over.is_empty()).then(|| (picked, over.join(", "), estimate.bracket))
            }
            _ => None,
        };
        let Some((bracket, over, least)) = over else {
            self.write(window, cx, move |user, deck| {
                user.set_deck_bracket(deck, picked)
            });
            return;
        };
        let this = cx.entity().downgrade();
        dialogs::propose(
            format!("Make it bracket {}?", called(bracket)),
            format!(
                "The deck has too much for that: {over}. Its cards make it {}. You can still pick \
                 it, but the deck will show that the two don't match.",
                at_least(least)
            ),
            format!("Use bracket {}", bracket.number()),
            window,
            cx,
            move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.write(window, cx, move |user, deck| {
                        user.set_deck_bracket(deck, picked)
                    });
                });
            },
        );
    }
}

/// "4, High-Power"
fn called(bracket: Bracket) -> String {
    format!("{}, {}", bracket.number(), bracket.name())
}

fn at_least(bracket: Bracket) -> String {
    match bracket {
        // There's none higher.
        Bracket::Unlimited => format!("bracket {}", called(bracket)),
        _ => format!("at least bracket {}", called(bracket)),
    }
}

/// The menu to pick a bracket from.
fn render_picker(
    picked: Option<Bracket>,
    estimate: Option<Bracket>,
    cx: &Context<DeckEditor>,
) -> impl IntoElement + use<> {
    let this = cx.entity().downgrade();
    let by_cards = match estimate {
        Some(estimate) => format!("Estimate ({})", estimate.number()),
        None => "Estimate".to_string(),
    };
    ui::icon_button("bracket-menu", IconName::ChevronDown)
        // The chevron ends where the sidebar does, not the button's edge.
        .mr(px(-6.))
        .tooltip("Change the bracket")
        .dropdown_menu(move |menu, _, _| {
            let item = |label: String, bracket: Option<Bracket>| {
                let this = this.clone();
                PopupMenuItem::new(label)
                    .checked(picked == bracket)
                    .on_click(move |_, window, cx| {
                        if bracket == picked {
                            return;
                        }
                        let _ = this.update(cx, |this, cx| this.pick_bracket(bracket, window, cx));
                    })
            };
            let brackets = Bracket::ALL.map(|b| item(called(b), Some(b)));
            (brackets.into_iter())
                .fold(menu, |menu, bracket| menu.item(bracket))
                .separator()
                .item(item(by_cards.clone(), None))
        })
}

/// A mark for a picked bracket that the cards are too much for; the tooltip has
/// what's wrong with it.
fn mismatch(picked: Bracket, estimate: &Estimate, cx: &App) -> Option<AnyElement> {
    let over = estimate.too_much_for(picked);
    if over.is_empty() {
        return None;
    }
    let least = estimate.bracket;
    let mark = div()
        .id("bracket-mismatch")
        // The rest of the line has a tooltip of its own.
        .occlude()
        .flex_none()
        .text_color(cx.theme().warning)
        .child(Icon::new(IconName::TriangleAlert).size(px(14.)))
        .tooltip(move |window, cx| {
            let over = over.clone();
            Tooltip::element(move |_, _| {
                v_flex()
                    .w(px(TOOLTIP_WIDTH))
                    .gap_2()
                    .child(Label::new(format!(
                        "This deck has too much for bracket {}:",
                        called(picked)
                    )))
                    .child(names(&over))
                    .child(Label::new(format!(
                        "Its cards make it {}.",
                        at_least(least)
                    )))
            })
            .p_3()
            .build(window, cx)
        })
        .test_support();
    Some(mark.into_any_element())
}

/// The bracket, `picked` or by the `estimate`, and what its games are like, with
/// what that means in a tooltip, and what puts the deck there if it's `hidden`.
fn headline(
    bracket: Bracket,
    picked: Option<Bracket>,
    estimate: Option<&Estimate>,
    room: Room,
    hidden: Vec<String>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let least = estimate.map(|e| e.bracket);
    let mark = picked
        .zip(estimate)
        .and_then(|(picked, estimate)| mismatch(picked, estimate, cx));
    h_flex()
        .id("bracket-estimate")
        .flex_1()
        .min_w_0()
        .gap(px(10.))
        .child(
            h_flex()
                .flex_none()
                .size(px(32.))
                .justify_center()
                .rounded(theme.radius)
                .bg(theme.primary)
                .child(
                    Label::new(bracket.number().to_string())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.primary_foreground),
                ),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            Label::new(match room {
                                Room::Line => format!("Bracket: {}", bracket.name()),
                                _ => bracket.name().to_string(),
                            })
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD),
                        )
                        .child(
                            Icon::new(IconName::Info)
                                .size_3()
                                .text_color(theme.muted_foreground),
                        )
                        .children(mark),
                )
                .when(room != Room::Line, |s| {
                    s.child(ui::muted(bracket.pace(), cx))
                }),
        )
        .tooltip(move |window, cx| {
            let hidden = hidden.clone();
            Tooltip::element(move |_, cx| about(picked, least, &hidden, cx))
                .p_3()
                .build(window, cx)
        })
        .test_support()
        .into_any_element()
}

/// `least` is the estimate, if there's one.
fn about(
    picked: Option<Bracket>,
    least: Option<Bracket>,
    hidden: &[String],
    cx: &App,
) -> impl IntoElement + use<> {
    let since = date::parse_ymd(bracket::SINCE).map_or_else(String::new, ui::date);
    let or = match least {
        Some(Bracket::Exhibition | Bracket::Battlecruiser) => {
            " Exhibition, the first, has the same limits: it's for decks that put their theme \
             before their power."
        }
        _ => "",
    };
    let what = match (picked, least) {
        (Some(_), Some(least)) => format!(
            "Picked for this deck, by how it's meant to play. The lowest bracket that allows its \
             cards is {}.{or}",
            called(least)
        ),
        (Some(_), None) => "Picked for this deck, by how it's meant to play.".to_string(),
        (None, _) => format!(
            "An estimate: the lowest bracket that allows these cards.{or} How the deck is meant \
             to play can put it higher."
        ),
    };
    v_flex()
        .w(px(TOOLTIP_WIDTH))
        .gap_2()
        .child(Label::new(what))
        .when(!hidden.is_empty(), |s| s.child(names(hidden)))
        .child(
            Label::new(format!("By Wizards' beta brackets of {since}"))
                .text_xs()
                .text_color(cx.theme().muted_foreground),
        )
}

fn names(what: &[String]) -> impl IntoElement + use<> {
    let more = what.len().saturating_sub(MAX_NAMED);
    v_flex()
        .max_w(px(TOOLTIP_WIDTH))
        .gap_1()
        .children(what.iter().take(MAX_NAMED).enumerate().map(|(ix, name)| {
            div()
                .id(ElementId::NamedInteger("bracket-card".into(), ix as u64))
                .child(Label::new(name.clone()))
        }))
        .when(more > 0, |s| {
            s.child(Label::new(format!("and {more} more")))
        })
}

//! Beside the deck: its mana curve, legality issues, and a search box to add
//! cards, or what's known of a deck that isn't the user's.

use std::collections::HashMap;

use gpui_kit::component::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, ElementId, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window, div, px,
};
use scrollrack_core::decks::arrange::TypeGroup;
use scrollrack_core::decks::{DeckCard, Slot};
use scrollrack_core::model::{Board, CardSummary};

use super::{DeckEditor, MAX_RESULTS, Origin, Results, SIDEBAR_WIDTH};
use crate::card_grid;
use crate::mana;
use crate::preferences;
use crate::ui;
use crate::user_data::DeckPage;

/// Mana curve buckets: 0 through 6, then 7+.
const CURVE_BUCKETS: usize = 8;
/// Of its tallest bar.
const CURVE_HEIGHT: f32 = 44.;
/// In windows shorter than this, the search results need its room.
const CURVE_MIN_HEIGHT: f32 = 680.;

impl DeckEditor {
    pub(super) fn render_sidebar(
        &mut self,
        page: &DeckPage,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let curve = (window.viewport_size().height >= px(CURVE_MIN_HEIGHT))
            .then(|| mana_curve(&page.list.cards, cx))
            .flatten();
        let boards: &[(&str, Board)] = &[
            ("Main", Board::Main),
            ("Side", Board::Sideboard),
            ("Maybe", Board::Maybe),
            ("Cmdr", Board::Commander),
        ];
        let selected = boards
            .iter()
            .position(|(_, b)| *b == self.add_board)
            .unwrap_or(0);
        let labels: Vec<&'static str> = boards.iter().map(|(l, _)| *l).collect();
        let this = cx.entity().downgrade();
        let board_picker = ui::segmented(
            "add-board",
            &labels,
            selected,
            move |i, _, cx| {
                let board = [
                    Board::Main,
                    Board::Sideboard,
                    Board::Maybe,
                    Board::Commander,
                ][i];
                let _ = this.update(cx, |this, cx| {
                    this.add_board = board;
                    cx.notify();
                });
            },
            cx,
        );

        // Copies already in the deck, by Oracle id, on the target board.
        let mut in_deck: HashMap<&str, u32> = HashMap::new();
        for c in page.list.cards.iter().filter(|c| c.board == self.add_board) {
            *in_deck.entry(c.oracle_id.as_str()).or_default() += c.quantity;
        }

        let results: AnyElement = match &self.results {
            Results::Idle => div()
                .p_2()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("Type a card name or any search; click + to add it.")
                .into_any_element(),
            Results::Error(e) => div()
                .p_2()
                .text_xs()
                .text_color(theme.danger)
                .child(e.clone())
                .into_any_element(),
            Results::Cards(cards, more) if cards.is_empty() && !more => div()
                .p_2()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("No cards found.")
                .into_any_element(),
            Results::Cards(cards, more) => {
                let cards = cards.clone();
                let more = *more;
                let rows: Vec<AnyElement> = cards
                    .iter()
                    .map(|c| {
                        let count = c
                            .oracle_id
                            .as_deref()
                            .and_then(|o| in_deck.get(o))
                            .copied()
                            .unwrap_or(0);
                        self.render_result(c, count, cx)
                    })
                    .collect();
                v_flex()
                    .gap(px(1.))
                    .children(rows)
                    .when(more, |s| {
                        s.child(
                            div()
                                .p_2()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!(
                                    "Showing the first {MAX_RESULTS}; refine the search for more."
                                )),
                        )
                    })
                    .into_any_element()
            }
        };

        v_flex()
            .w(px(SIDEBAR_WIDTH))
            .flex_none()
            .h_full()
            .pt_3()
            .pl_2()
            // Up to where the toolbar ends.
            .pr_4()
            .gap_6()
            .children(curve)
            .child(self.render_legality(page, cx))
            .when_some(self.preview.clone(), |sidebar, preview| {
                sidebar.children(render_about(&preview.origin, cx))
            })
            .when(self.editable(), |sidebar| {
                sidebar.child(
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .gap_2()
                        .child(ui::section_title("Add cards", cx))
                        .child(
                            crate::query_box::query_box(&self.search)
                                .bordered(false)
                                .bg(theme.muted),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("to"),
                                )
                                .child(board_picker),
                        )
                        .child(
                            div()
                                .id("add-results")
                                // Its text lines up with the rest of the sidebar's,
                                // and the rows' highlight sticks out.
                                .mx(px(-8.))
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .child(results),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_result(
        &self,
        card: &CardSummary,
        in_deck: u32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let id = card.id.clone();
        let add_id = card.id.clone();
        let board = self.add_board;
        h_flex()
            .id(ElementId::Name(format!("result-{}", card.id).into()))
            .gap_2()
            .px_2()
            .py_1()
            .rounded(theme.radius)
            .hover(|s| s.bg(theme.secondary_hover))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.open_card(id.clone(), None, cx)))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap_2()
                            .text_sm()
                            .child(div().min_w_0().truncate().child(card.name.clone()))
                            .children((card.game_changer).then(|| {
                                card_grid::game_changer_chip(&format!("result-{}", card.id))
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(card.type_line.clone().unwrap_or_default()),
                    ),
            )
            .children(
                card.mana_cost
                    .as_deref()
                    .filter(|c| !c.is_empty())
                    .map(|c| mana::mana_cost(c, cx)),
            )
            .when(in_deck > 0, |s| {
                s.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("×{in_deck}")),
                )
            })
            .child(
                Button::new(ElementId::Name(format!("add-{}", card.id).into()))
                    .icon(IconName::Plus)
                    .small()
                    .ghost()
                    .tooltip(format!("Add to {}", board.display_name().to_lowercase()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.add(Slot::new(board, add_id.clone()), 1, window, cx)
                    })),
            )
            .into_any_element()
    }

    fn render_legality(&self, page: &DeckPage, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let format = page.list.deck.format.as_deref();
        let body: AnyElement = match format {
            None => div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("Pick a format in the ⋯ menu to check this deck's legality.")
                .into_any_element(),
            Some(f) if page.issues.is_empty() => h_flex()
                .gap_2()
                .text_sm()
                .text_color(theme.success)
                .child(IconName::CircleCheck)
                .child(format!("Legal in {}", ui::format_name(Some(f))))
                .into_any_element(),
            Some(_) => v_flex()
                .id("legality-issues")
                .w_full()
                .max_h(px(220.))
                .overflow_y_scroll()
                .gap_1()
                .children(page.issues.iter().map(|issue| {
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_start()
                        .text_xs()
                        .child(
                            div()
                                .pt(px(2.))
                                .flex_none()
                                .text_color(theme.danger)
                                .child(IconName::CircleAlert),
                        )
                        .child(div().flex_1().min_w_0().child(issue.message.clone()))
                }))
                .into_any_element(),
        };
        v_flex()
            .gap_2()
            .child(ui::section_title(
                match page.issues.len() {
                    0 => "Legality".to_string(),
                    n => format!("Legality · {}", ui::plural(n as u32, "issue", "issues")),
                },
                cx,
            ))
            .child(body)
            .children(game_changers(page, cx))
            .into_any_element()
    }
}

/// How many game changers a Commander deck plays, and the brackets that allow
/// as many. Without a format it's only said of a deck that has some; in other
/// formats they mean nothing.
fn game_changers(page: &DeckPage, cx: &App) -> Option<AnyElement> {
    let copies: u32 = (page.list.cards.iter())
        .filter(|c| matches!(c.board, Board::Main | Board::Commander))
        .filter(|c| c.card.as_ref().is_some_and(|c| c.game_changer))
        .map(|c| c.quantity)
        .sum();
    match page.list.deck.format.as_deref() {
        Some("commander") => {}
        None if copies > 0 => {}
        _ => return None,
    }
    let count = match copies {
        0 => "No game changers".to_string(),
        n => ui::plural(n, "game changer", "game changers"),
    };
    let brackets = match copies {
        0 => "Any bracket",
        1..=3 => "Bracket 3 or higher",
        _ => "Bracket 4 or higher",
    };
    let line = h_flex()
        .id("deck-game-changers")
        .gap_2()
        .child(Label::new(count).text_sm())
        .child(
            Label::new(brackets)
                .text_xs()
                .text_color(cx.theme().muted_foreground),
        )
        .test_support();
    Some(line.into_any_element())
}

/// Bars of the main deck's (and commander's) non-land cards by mana value,
/// `None` without any.
fn mana_curve(cards: &[DeckCard], cx: &App) -> Option<AnyElement> {
    let theme = cx.theme();
    let bar = preferences::outline(cx);
    let mut buckets = [0u32; CURVE_BUCKETS];
    for c in cards
        .iter()
        .filter(|c| matches!(c.board, Board::Main | Board::Commander))
        .filter(|c| TypeGroup::of_card(c) != TypeGroup::Lands)
    {
        let i = (c.cmc.max(0.) as usize).min(CURVE_BUCKETS - 1);
        buckets[i] += c.quantity;
    }
    let max = buckets.iter().copied().max().filter(|max| *max > 0)?;
    let small = |text: String| {
        div()
            .text_size(px(10.))
            .line_height(px(12.))
            .text_color(theme.muted_foreground)
            .child(text)
    };
    let bars = buckets.iter().enumerate().map(|(i, &copies)| {
        let height = copies as f32 / max as f32 * CURVE_HEIGHT;
        let value = match i == CURVE_BUCKETS - 1 {
            true => format!("{i}+"),
            false => i.to_string(),
        };
        v_flex()
            .flex_1()
            .items_center()
            .gap(px(3.))
            .children((copies > 0).then(|| small(copies.to_string())))
            .child(
                div()
                    .w_full()
                    .h(px(height.max(2.)))
                    .rounded_t(px(3.))
                    .bg(match copies {
                        0 => theme.muted,
                        _ => bar.opacity(0.75),
                    }),
            )
            .child(small(value))
    });
    let section = v_flex()
        .id("mana-curve")
        .gap_2()
        .child(ui::section_title("Mana curve", cx))
        .child(h_flex().items_end().gap(px(6.)).children(bars))
        .test_support();
    Some(section.into_any_element())
}

/// What's known of a deck from a deck site.
fn render_about(origin: &Origin, cx: &App) -> Option<AnyElement> {
    let Origin::Site { name, about, .. } = origin else {
        return None;
    };
    let muted = cx.theme().muted_foreground;
    let about = v_flex()
        .gap_2()
        .child(ui::section_title(format!("On {name}"), cx))
        .children(about.iter().enumerate().map(|(ix, line)| {
            div()
                .id(ElementId::NamedInteger("deck-about".into(), ix as u64))
                .child(Label::new(line.clone()).text_sm().text_color(muted))
        }));
    Some(about.into_any_element())
}

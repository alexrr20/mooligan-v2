//! The combos in a deck, and the cards that would add more.

use std::collections::HashSet;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, ElementId, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, div, px,
};
use scrollrack_core::combos::{Combo, Found, Info, Lack, Near, SITE_URL};
use scrollrack_core::date;
use scrollrack_core::decks::Slot;
use scrollrack_core::model::{Board, CardSummary, Finish};

use super::DeckEditor;
use super::cards::PADDING;
use crate::card_detail::Listed;
use crate::card_grid;
use crate::combos::Combos;
use crate::mana;
use crate::ui;
use crate::user_data::run;

const CARD_WIDTH: f32 = 104.;
/// Entries of a list shown at first, and that many more each time.
const PAGE: usize = 25;

/// What's on the pane.
pub(super) struct ComboPane {
    state: State,
    /// Of what's in [`Combos`], when the deck was last compared with it: here,
    /// or for its bracket.
    pub(super) version: u64,
    /// The ids of the combos with their steps shown.
    open: HashSet<String>,
    included: usize,
    near: usize,
}

enum State {
    Loading,
    /// Nothing was downloaded yet.
    None,
    Loaded(Found, Info),
    Failed(SharedString),
}

impl Default for ComboPane {
    fn default() -> Self {
        Self {
            state: State::Loading,
            version: 0,
            open: HashSet::new(),
            included: PAGE,
            near: PAGE,
        }
    }
}

impl DeckEditor {
    /// Look for the combos in the deck as it is now. What was found before
    /// shows until then.
    pub(super) fn load_combos(&mut self, cx: &mut Context<Self>) {
        let (super::State::Loaded(page), Some(combos)) = (&self.state, Combos::global(cx)) else {
            return;
        };
        let (user, list) = (self.user.clone(), page.list.clone());
        let combos = combos.read(cx);
        let store = combos.store.clone();
        self.combos.version = combos.version;
        self.combos_task = Some(run(
            cx,
            move || user.combos(&store, &list),
            |this, result, cx| {
                this.combos.state = match result {
                    Ok(Some((found, info))) => State::Loaded(found, info),
                    Ok(None) => State::None,
                    Err(e) => State::Failed(e.into()),
                };
                cx.notify();
            },
        ));
    }

    /// Something happened to the combos there are.
    pub(super) fn combos_changed(&mut self, version: u64, cx: &mut Context<Self>) {
        if version != self.combos.version {
            // Which looks for them again if they show.
            self.reload(cx);
        }
        if self.pane == super::Pane::Combos {
            cx.notify();
        }
    }

    pub(super) fn render_combos(&self, cx: &mut Context<Self>) -> AnyElement {
        let (found, info) = match &self.combos.state {
            State::Loaded(found, info) => (found, info),
            State::Loading => {
                return centered()
                    .child(ui::muted("Looking for combos…", cx))
                    .into_any_element();
            }
            State::Failed(e) => {
                let error = format!("Couldn't look for combos: {e}");
                return centered().child(ui::muted(error, cx)).into_any_element();
            }
            State::None => return self.render_no_combos(cx),
        };
        // Each is drawn once in the cache, however many combos it's in.
        let shown = (found.included.iter().take(self.combos.included))
            .flat_map(|c| &c.cards)
            .chain(
                (found.near.iter().take(self.combos.near)).filter_map(|n| match &n.lack {
                    Lack::Card { card, .. } => Some(&**card),
                    Lack::Kind(_) => None,
                }),
            )
            .map(|card| card.id.as_str())
            .collect::<HashSet<_>>()
            .len();
        self.decoded.update(cx, |decoded, _| decoded.reserve(shown));

        let included: Vec<AnyElement> = (found.included.iter().take(self.combos.included))
            .map(|combo| self.render_combo(combo, cx))
            .collect();
        let near: Vec<AnyElement> = (found.near.iter().take(self.combos.near))
            .map(|near| self.render_near(near, cx))
            .collect();
        let nothing = included.is_empty() && near.is_empty();
        let more_included = found.included.len() > self.combos.included;
        let more_near = found.near.len() > self.combos.near;
        div()
            .id("deck-combos")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .p(px(PADDING))
                    .gap_8()
                    .child(
                        v_flex()
                            .gap_5()
                            .child(title(
                                format!(
                                    "In this deck · {}",
                                    ui::count(found.included.len() as u64)
                                ),
                                cx,
                            ))
                            .when(included.is_empty(), |s| {
                                s.child(ui::muted(
                                    match nothing {
                                        true => "No known combos, and none that are one card away.",
                                        false => "No known combos yet.",
                                    },
                                    cx,
                                ))
                            })
                            .children(included)
                            .when(more_included, |s| {
                                s.child(more("combos-more").on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.combos.included += PAGE;
                                        cx.notify();
                                    },
                                )))
                            }),
                    )
                    .when(!near.is_empty(), |s| {
                        s.child(
                            v_flex()
                                .gap_5()
                                .child(title("One card away".into(), cx))
                                .children(near)
                                .when(more_near, |s| {
                                    s.child(more("combos-more-near").on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.combos.near += PAGE;
                                            cx.notify();
                                        },
                                    )))
                                }),
                        )
                    })
                    .child(self.render_source(info, cx)),
            )
            .test_support()
            .into_any_element()
    }

    /// Before there's anything to compare the deck with.
    fn render_no_combos(&self, cx: &mut Context<Self>) -> AnyElement {
        centered()
            .child(Label::new("Which combos are in this deck?").font_weight(FontWeight::SEMIBOLD))
            .child(
                div()
                    .max_w(px(420.))
                    .text_sm()
                    .text_center()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        "Scroll Rack can get the combos Commander Spellbook knows, a download of \
                         about 36 MB, and look for them in your decks. That works offline, and \
                         your decks stay on this device.",
                    ),
            )
            .child(self.render_update("Get combos", true, cx))
            .into_any_element()
    }

    /// The button to get what's new, or how that's going.
    fn render_update(
        &self,
        label: &'static str,
        primary: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(combos) = Combos::global(cx) else {
            return div().into_any_element();
        };
        let (progress, error) = {
            let combos = combos.read(cx);
            (combos.progress, combos.error.clone())
        };
        let danger = cx.theme().danger;
        h_flex()
            .flex_wrap()
            .gap_3()
            .when(primary, |s| s.flex_col())
            .child(
                Button::new("combos-update")
                    .small()
                    .label(label)
                    .map(|b| if primary { b.primary() } else { b.ghost() })
                    .loading(progress.is_some())
                    .on_click(move |_, _, cx| combos.update(cx, |combos, cx| combos.update(cx))),
            )
            .children(progress.map(|read| {
                ui::muted(
                    match read {
                        0 => "Asking Commander Spellbook…".to_string(),
                        read => format!("{} combos so far…", ui::count(read)),
                    },
                    cx,
                )
            }))
            .children(error.map(|e| Label::new(e).text_xs().text_color(danger)))
            .into_any_element()
    }

    /// Whose work this is, and from when.
    fn render_source(&self, info: &Info, cx: &mut Context<Self>) -> AnyElement {
        let made = (info.made.as_deref())
            .and_then(date::parse_ymd)
            .map(|day| format!(" as of {}", ui::date(day)))
            .unwrap_or_default();
        h_flex()
            .flex_wrap()
            .gap_2()
            .child(ui::muted(
                format!("{} known combos{made}, from", ui::count(info.combos)),
                cx,
            ))
            .child(
                Button::new("combos-site")
                    .link()
                    .xsmall()
                    .label("Commander Spellbook")
                    .on_click(|_, _, cx| cx.open_url(SITE_URL)),
            )
            .child(self.render_update("Check for new ones", false, cx))
            .into_any_element()
    }

    fn render_combo(&self, combo: &Combo, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let open = self.combos.open.contains(&combo.id);
        let cards: Vec<AnyElement> = (combo.cards.iter())
            .map(|card| self.render_piece(&combo.id, card, cx))
            .collect();
        let (id, url) = (combo.id.clone(), combo.url());
        let named = |what: &str| ElementId::Name(format!("{what}-{}", combo.id).into());
        let buttons = h_flex()
            .gap_1()
            // The text lines up with what's above, not the button's edge.
            .ml(px(-8.))
            .child(
                Button::new(named("combo-steps"))
                    .ghost()
                    .small()
                    .icon(match open {
                        true => IconName::ChevronDown,
                        false => IconName::ChevronRight,
                    })
                    .label("How it works")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.combos.open.remove(&id) {
                            this.combos.open.insert(id.clone());
                        }
                        cx.notify();
                    })),
            )
            .child(
                Button::new(named("combo-page"))
                    .ghost()
                    .small()
                    .icon(IconName::ExternalLink)
                    .tooltip("Open on Commander Spellbook")
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        let about = v_flex()
            .flex_1()
            // Below the cards if there's no room beside them.
            .min_w(px(260.))
            .gap_2()
            .child(
                Label::new(combo.results.join(" · "))
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .when(!combo.kinds.is_empty(), |s| {
                s.child(ui::muted(
                    format!("With a {}", combo.kinds.join(", a ")),
                    cx,
                ))
            })
            .when(!combo.check.is_empty(), |s| {
                s.child(
                    h_flex()
                        .gap(px(6.))
                        .text_xs()
                        .child(
                            Icon::new(IconName::Info)
                                .size_3()
                                .flex_none()
                                .text_color(cx.theme().warning),
                        )
                        .child(Label::new(format!(
                            "Check that the deck has: {}",
                            combo.check.join(", ")
                        ))),
                )
            })
            .child(buttons)
            .when(open, |s| {
                s.child(
                    v_flex()
                        .id(named("combo-text"))
                        .test_support()
                        .max_w(px(680.))
                        .gap_2()
                        .text_sm()
                        .when(!combo.mana.is_empty(), |s| {
                            s.child(mana::rules_text(&format!("Needs {}", combo.mana)))
                        })
                        .children(
                            (combo.prerequisites.iter())
                                .map(|line| div().text_color(muted).child(mana::rules_text(line))),
                        )
                        .children(combo.steps.iter().enumerate().map(|(i, line)| {
                            h_flex()
                                .items_start()
                                .gap_2()
                                .child(
                                    div()
                                        .w(px(20.))
                                        .flex_none()
                                        .text_color(muted)
                                        .child(format!("{}.", i + 1)),
                                )
                                .child(div().flex_1().min_w_0().child(mana::rules_text(line)))
                        })),
                )
            });
        h_flex()
            .id(named("combo"))
            .flex_wrap()
            .items_start()
            .gap_4()
            .child(h_flex().flex_wrap().items_start().gap_2().children(cards))
            .child(about)
            .test_support()
            .into_any_element()
    }

    /// A card, as one of what `of` is about.
    fn render_piece(&self, of: &str, card: &CardSummary, cx: &mut Context<Self>) -> AnyElement {
        let finish = self.finish_of(&card.id).unwrap_or_default();
        let (images, decoded) = (&self.images, &self.decoded);
        let picture = card_grid::picture(card, finish, px(CARD_WIDTH), images, decoded, cx);
        let ring = cx.theme().ring;
        let selected = self.selected.as_deref() == Some(card.id.as_str());
        let id = card.id.clone();
        div()
            .id(ElementId::Name(format!("piece-{of}-{id}").into()))
            .flex_none()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                let card = Listed {
                    finish: this.finish_of(&id),
                    ..Listed::new(id.clone())
                };
                this.open_card(card, cx)
            }))
            .child(match selected {
                true => picture.border_color(ring),
                false => picture,
            })
            .test_support()
            .into_any_element()
    }

    /// A card the deck could have, and what for.
    fn render_near(&self, near: &Near, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let success = cx.theme().success;
        let name = near.lack.name().to_string();
        let picture = match &near.lack {
            Lack::Card { card, .. } => self.render_piece("near", card, cx),
            Lack::Kind(name) => div()
                .flex_none()
                .child(card_grid::unknown(
                    format!("Any {name}"),
                    Finish::Nonfoil,
                    px(CARD_WIDTH),
                    cx,
                ))
                .into_any_element(),
        };
        let owned = match &near.lack {
            Lack::Card { owned: 0, .. } => {
                Some(Label::new("Not in your collection").text_color(muted))
            }
            Lack::Card { owned, .. } => {
                Some(Label::new(format!("You own {owned}")).text_color(success))
            }
            Lack::Kind(_) => None,
        };
        let add = match &near.lack {
            Lack::Card { card, .. } if self.editable() => {
                let id = card.id.clone();
                Some(
                    Button::new(ElementId::Name(format!("combo-add-{id}").into()))
                        .small()
                        .icon(IconName::Plus)
                        .label("Add")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.add(Slot::new(Board::Main, id.clone()), 1, window, cx)
                        })),
                )
            }
            _ => None,
        };
        let rest = near.total - near.combos.len() as u32;
        h_flex()
            .id(ElementId::Name(format!("near-{name}").into()))
            .items_start()
            .gap_4()
            .child(picture)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_3()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        Label::new(name)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .truncate(),
                                    )
                                    .children(owned.map(|owned| owned.text_xs())),
                            )
                            .children(add),
                    )
                    .children(near.combos.iter().map(|combo| {
                        let url = combo.url();
                        v_flex()
                            .id(ElementId::Name(
                                format!("near-{}-{}", near.lack.name(), combo.id).into(),
                            ))
                            .text_sm()
                            .cursor_pointer()
                            .hover(|s| s.underline())
                            .on_click(move |_, _, cx| cx.open_url(&url))
                            .child(Label::new(format!("With {}", with(combo))))
                            .child(
                                Label::new(combo.results.join(" · "))
                                    .text_xs()
                                    .text_color(muted),
                            )
                    }))
                    .when(rest > 0, |s| {
                        s.child(ui::muted(
                            format!("And {}", ui::plural(rest, "more combo", "more combos")),
                            cx,
                        ))
                    }),
            )
            .test_support()
            .into_any_element()
    }
}

/// What the deck has of a combo.
fn with(combo: &Combo) -> String {
    let cards = combo.cards.iter().map(|c| c.name.clone());
    let kinds = combo.kinds.iter().chain(&combo.check);
    (cards.chain(kinds.map(|kind| format!("any {kind}"))))
        .collect::<Vec<_>>()
        .join(" + ")
}

/// Of a list. The id tells its label from others'.
fn title(text: String, cx: &App) -> impl IntoElement + use<> {
    Label::new(text.clone())
        .id(SharedString::from(text))
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
}

fn more(id: &'static str) -> Button {
    Button::new(id).small().label("Show more")
}

fn centered() -> gpui_kit::Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .items_center()
        .justify_center()
        .gap_3()
        .p_6()
}

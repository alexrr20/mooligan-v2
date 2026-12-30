//! A dialog with the cards a deck needs that aren't in the collection, and the
//! ways to buy them.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::label::Label;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Task,
    Window, div, px,
};
use scrollrack_core::decks::shopping::{self, Cart, Missing};
use scrollrack_core::model::Marketplace;

use crate::preferences::Preferences;
use crate::ui::{self, DialogPresentation as _};
use crate::user_data::{UserData, run};

enum State {
    Loading,
    Loaded(Vec<Missing>),
    Failed(SharedString),
}

/// The cards to buy, and the ways to: the content of a dialog.
pub struct ShoppingList {
    market: Marketplace,
    state: State,
    /// Most people have plenty of these that aren't in their collection.
    basic_lands: bool,
    _load: Task<()>,
}

impl ShoppingList {
    /// `load` has what's missing, with prices of the store picked in the
    /// settings. It runs in the background.
    pub fn new(
        load: impl FnOnce() -> Result<Vec<Missing>, String> + Send + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let market = Preferences::current(cx).marketplace;
        Self {
            market,
            state: State::Loading,
            basic_lands: false,
            _load: run(cx, load, |this, result, cx| {
                this.state = match result {
                    Ok(cards) => State::Loaded(cards),
                    Err(e) => State::Failed(e.into()),
                };
                cx.notify();
            }),
        }
    }

    /// The cards to buy.
    fn cards(&self) -> Vec<&Missing> {
        let State::Loaded(cards) = &self.state else {
            return Vec::new();
        };
        (cards.iter())
            .filter(|c| self.basic_lands || !c.basic_land)
            .collect()
    }

    fn copy(&self, window: &mut Window, cx: &mut Context<Self>) {
        let text = shopping::text(self.cards());
        ui::copy_to_clipboard(text, "the missing cards", window, cx);
    }

    fn buy(&self, window: &mut Window, cx: &mut Context<Self>) {
        match shopping::cart(self.market, self.cards()) {
            Cart::Filled(url) => cx.open_url(&url),
            Cart::Paste(url) => {
                self.copy(window, cx);
                cx.open_url(&url);
            }
        }
    }

    fn render_card(&self, card: &Missing, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let url = self.market.search_url(&card.name);
        let has = card.needed - card.quantity;
        h_flex()
            // Labels are identified by where they are.
            .id(SharedString::from(format!("missing-{}", card.card_id)))
            .gap_3()
            .py(px(3.))
            .text_sm()
            .child(
                Label::new(card.quantity.to_string())
                    .w(px(28.))
                    .flex_none()
                    .text_right()
                    .text_color(theme.muted_foreground),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(Label::new(card.name.clone()).min_w_0().truncate())
                    .when(has > 0, |row| {
                        row.child(
                            Label::new(format!("you have {has} of {}", card.needed))
                                .flex_none()
                                .text_xs()
                                .text_color(theme.muted_foreground),
                        )
                    }),
            )
            .child(match card.price {
                Some(price) => Label::new(ui::money(
                    self.market.currency(),
                    price * f64::from(card.quantity),
                )),
                None => Label::new("no price").text_color(theme.muted_foreground),
            })
            .child(
                ui::icon_button(
                    SharedString::from(format!("buy-{}", card.card_id)),
                    IconName::ExternalLink,
                )
                .tooltip(format!("Find on {}", self.market.name()))
                .on_click(move |_, _, cx| cx.open_url(&url)),
            )
            .into_any_element()
    }

    fn render_basic_lands(&self, all: &[Missing], cx: &mut Context<Self>) -> Option<AnyElement> {
        let copies: u32 = (all.iter().filter(|c| c.basic_land))
            .map(|c| c.quantity)
            .sum();
        (copies > 0).then(|| {
            Checkbox::new("buy-basic-lands")
                .label(format!("Basic lands ({copies})"))
                .checked(self.basic_lands)
                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                    this.basic_lands = *checked;
                    cx.notify();
                }))
                .into_any_element()
        })
    }
}

impl Render for ShoppingList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let all = match &self.state {
            State::Loading => return ui::muted("Loading…", cx),
            State::Failed(e) => return ui::muted(format!("Couldn't load the cards: {e}"), cx),
            State::Loaded(all) => all,
        };
        let cards = self.cards();
        let market = self.market.name();
        let copies: u32 = cards.iter().map(|c| c.quantity).sum();
        let total: f64 = (cards.iter())
            .filter_map(|c| Some(c.price? * f64::from(c.quantity)))
            .sum();
        let cart = shopping::cart(self.market, cards.iter().copied());
        let hint = match cart {
            Cart::Filled(_) => format!(
                "Prices are of each card's cheapest printing. {market} opens with the list filled in, \
                 to pick printings and sellers there."
            ),
            Cart::Paste(_) => format!(
                "Prices are of each card's cheapest printing. {market} opens with the list copied, \
                 to paste into a list there."
            ),
        };
        v_flex()
            .gap_3()
            .child(match cards.is_empty() {
                true => ui::muted(
                    match all.is_empty() {
                        true => "Your collection has every card of this deck.",
                        false => "Only basic lands are missing.",
                    },
                    cx,
                ),
                false => div()
                    .id("missing-cards")
                    .max_h(px(360.))
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .pr_3()
                            .children(cards.iter().map(|c| self.render_card(c, cx))),
                    )
                    .into_any_element(),
            })
            .child(
                h_flex()
                    .justify_between()
                    .gap_3()
                    .child(
                        Label::new(format!(
                            "{} · about {}",
                            ui::plural(copies, "card", "cards"),
                            ui::money(self.market.currency(), total)
                        ))
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD),
                    )
                    .children(self.render_basic_lands(all, cx)),
            )
            .child(ui::muted(hint, cx))
            .child(
                DialogFooter::new()
                    .child(
                        Button::new("missing-copy")
                            .label("Copy list")
                            .disabled(cards.is_empty())
                            .on_click(cx.listener(|this, _, window, cx| this.copy(window, cx))),
                    )
                    .child(
                        Button::new("missing-buy")
                            .primary()
                            .icon(IconName::ExternalLink)
                            .label(format!("Buy on {market}"))
                            .disabled(cards.is_empty())
                            .on_click(cx.listener(|this, _, window, cx| this.buy(window, cx))),
                    ),
            )
            .into_any_element()
    }
}

/// Show what's missing from a deck.
pub fn open(user: UserData, deck_id: String, window: &mut Window, cx: &mut App) {
    let market = Preferences::current(cx).marketplace;
    open_with(move || user.missing_cards(&deck_id, market), window, cx);
}

/// Show the copies `load` says are missing.
pub fn open_with(
    load: impl FnOnce() -> Result<Vec<Missing>, String> + Send + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let list = cx.new(|cx| ShoppingList::new(load, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .presented()
            .title("Missing cards")
            .w(px(520.))
            .child(list.clone())
    });
}

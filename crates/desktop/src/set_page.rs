//! One set's page on the Sets tab, or a Secret Lair drop's: all its cards, every printing, in
//! collector number order.

use std::sync::Arc;

use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, SharedString,
    Styled as _, Subscription, Task, Window, div, px,
};
use scrollrack_core::date;
use scrollrack_core::sets::CardSet;

use crate::card_grid::{CardGrid, GridEvent};
use crate::catalog::Catalog;
use crate::image_cache::LruImageCache;
use crate::sets_view::{SetSymbols, countdown, message, type_label};
use crate::ui;
use crate::user_data::{Revision, run};

const SYMBOL: f32 = 28.;

pub enum SetPageEvent {
    Back,
    /// Open the card with this Scryfall id.
    OpenCard(String),
}

enum State {
    Loading,
    /// The grid has this many cards.
    Loaded(usize),
    Failed(SharedString),
}

pub struct SetPage {
    catalog: Catalog,
    set: CardSet,
    state: State,
    grid: Entity<CardGrid>,
    symbols: SetSymbols,
    focus: FocusHandle,
    load: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SetPageEvent> for SetPage {}

impl SetPage {
    pub fn new(
        catalog: Catalog,
        set: CardSet,
        decoded: Entity<LruImageCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        let grid = cx.new(|cx| CardGrid::new(decoded, cx));
        let symbols = SetSymbols::new(cx);
        let subscriptions = vec![
            cx.subscribe(&grid, |_, _, event, cx| match event {
                GridEvent::Open(card) => cx.emit(SetPageEvent::OpenCard(card.id.clone())),
            }),
            symbols.observe(cx),
            Revision::on_catalog(cx, Self::reload),
        ];
        let mut this = Self {
            catalog,
            set,
            state: State::Loading,
            grid,
            symbols,
            focus: cx.focus_handle(),
            load: None,
            _subscriptions: subscriptions,
        };
        this.reload(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let (catalog, shown) = (self.catalog.clone(), self.set.clone());
        self.load = Some(run(
            cx,
            move || catalog.set_cards(&shown),
            |this, result, cx| {
                this.state = match result {
                    Ok(cards) => {
                        let count = cards.len();
                        this.grid
                            .update(cx, |grid, cx| grid.update_cards(Arc::from(cards), cx));
                        State::Loaded(count)
                    }
                    Err(e) => State::Failed(e.into()),
                };
                cx.notify();
            },
        ));
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    /// See [`CardGrid::set_width`].
    pub fn set_width(&self, width: Pixels, cx: &mut Context<Self>) {
        self.grid.update(cx, |grid, _| grid.set_width(width));
    }

    /// The set's cards, in order.
    pub fn card_ids(&self, cx: &App) -> Vec<String> {
        self.grid.read(cx).card_ids()
    }

    pub fn set_selected(&self, id: Option<String>, cx: &mut Context<Self>) {
        self.grid.update(cx, |grid, cx| grid.set_selected(id, cx));
    }
}

impl Render for SetPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let foreground = cx.theme().foreground;
        let symbol = self.symbols.render(&self.set, SYMBOL, foreground, cx);
        let theme = cx.theme();
        let mut facts = vec![type_label(&self.set)];
        if let State::Loaded(count) = self.state {
            facts.push(ui::plural(count as u32, "card", "cards"));
        }
        facts.push(match self.set.release_day() {
            Some(day) => ui::date(day),
            None => "No date yet".to_string(),
        });
        let header = h_flex()
            .px_4()
            .py_3()
            .gap_3()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(
                ui::back_button("set-back", "Back to sets")
                    // Closer to the symbol than the header's gap.
                    .mr(px(-8.))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SetPageEvent::Back))),
            )
            .child(symbol)
            .child(
                v_flex()
                    .min_w_0()
                    .flex_1()
                    .gap(px(2.))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_lg()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(self.set.name.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child(self.set.code.to_uppercase()),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .truncate()
                            .text_color(theme.muted_foreground)
                            .child(facts.join(" · ")),
                    ),
            )
            .children(countdown(&self.set, date::today(), cx));
        let body = match &self.state {
            State::Loading => message("Loading cards…", cx),
            State::Failed(e) => message(format!("Couldn't load the cards: {e}"), cx),
            // The set list can be newer than the cards (`scrollrack sets`).
            State::Loaded(0) => message(
                "The catalog has no cards from this set yet. Update the card data in Settings to get the latest.",
                cx,
            ),
            State::Loaded(_) => div()
                .flex_1()
                .min_h_0()
                .child(self.grid.clone())
                .into_any_element(),
        };
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .child(header)
            .child(body)
    }
}

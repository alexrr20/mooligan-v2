//! The row of filters above the search results: colors, type, mana value
//! and so on, for searching without knowing the query syntax.
//!
//! The filters live in the query itself (see [`scrollrack_core::search::filters`]):
//! a click edits the text in the search box, and typing there updates the
//! controls.

use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, TestSupportExt as _,
    UniformListScrollHandle, Window, div, px, uniform_list,
};
use scrollrack_core::model::{Currency, Marketplace, color, format};
use scrollrack_core::search::ast::{Direction, OrderKey, Rarity};
use scrollrack_core::search::filters::{
    Amount, Bound, CARD_TYPES, ColorMode, Colors, Filters, Sort,
};
use scrollrack_core::sets::CardSet;

use crate::card_grid;
use crate::catalog::Catalog;
use crate::mana;
use crate::preferences::{self, Preferences};
use crate::search_view::SearchView;
use crate::ui;
use crate::user_data::{Revision, run};

/// Size of the color buttons.
const COLOR: f32 = 22.;
const SET_ROW: f32 = 30.;

const COLORS: [(u8, &str, &str); 6] = [
    (color::W, "W", "White"),
    (color::U, "U", "Blue"),
    (color::B, "B", "Black"),
    (color::R, "R", "Red"),
    (color::G, "G", "Green"),
    (0, "C", "Colorless"),
];

/// Short label for the button, and what it means for the menu.
const COLOR_MODES: [(ColorMode, &str, &str); 4] = [
    (
        ColorMode::Including,
        "Including",
        "Including these colors (others allowed)",
    ),
    (ColorMode::Exactly, "Exactly", "Exactly these colors"),
    (
        ColorMode::AtMost,
        "At most",
        "At most these colors (no others)",
    ),
    (
        ColorMode::Identity,
        "Commander",
        "Fits a commander of these colors",
    ),
];

const BOUNDS: [Bound; 3] = [Bound::Exactly, Bound::AtMost, Bound::AtLeast];
const BOUND_LABELS: [&str; 3] = ["Exactly", "Or less", "Or more"];
const MAX_MANA_VALUE: u8 = 8;

const RARITIES: [(Rarity, &str); 4] = [
    (Rarity::Common, "Common"),
    (Rarity::Uncommon, "Uncommon"),
    (Rarity::Rare, "Rare"),
    (Rarity::Mythic, "Mythic"),
];

const PRICES: [(Bound, f64); 8] = [
    (Bound::AtMost, 1.),
    (Bound::AtMost, 5.),
    (Bound::AtMost, 10.),
    (Bound::AtMost, 25.),
    (Bound::AtMost, 50.),
    (Bound::AtLeast, 10.),
    (Bound::AtLeast, 50.),
    (Bound::AtLeast, 100.),
];

const fn sort(key: OrderKey, direction: Option<Direction>) -> Option<Sort> {
    Some(Sort { key, direction })
}

/// The prices are the marketplace's, see [`sorts`].
const SORTS: [(Option<Sort>, &str); 10] = [
    (None, "Name"),
    (sort(OrderKey::Released, None), "Newest"),
    (sort(OrderKey::Released, Some(Direction::Asc)), "Oldest"),
    (sort(OrderKey::Cmc, None), "Mana value, low to high"),
    (
        sort(OrderKey::Cmc, Some(Direction::Desc)),
        "Mana value, high to low",
    ),
    (
        sort(OrderKey::Usd, Some(Direction::Asc)),
        "Price, low to high",
    ),
    (sort(OrderKey::Usd, None), "Price, high to low"),
    (sort(OrderKey::Edhrec, None), "Popularity (EDHREC)"),
    (sort(OrderKey::Rarity, None), "Rarity"),
    (sort(OrderKey::Set, None), "Set and number"),
];

/// [`SORTS`] by the prices of `market`.
fn sorts(market: Marketplace) -> [(Option<Sort>, &'static str); 10] {
    SORTS.map(|(sort, label)| {
        let sort = sort.map(|sort| match (sort.key, market) {
            (OrderKey::Usd, Marketplace::Cardmarket) => Sort {
                key: OrderKey::Eur,
                ..sort
            },
            _ => sort,
        });
        (sort, label)
    })
}

pub struct FilterBar {
    catalog: Catalog,
    search: Entity<SearchView>,
    /// The filters in the current query.
    filters: Filters,
    /// What picking a color or a mana value starts with: the last choice.
    color_mode: ColorMode,
    bound: Bound,
    subtype: Entity<InputState>,
    text: Entity<InputState>,
    /// Every set, newest first.
    sets: Vec<CardSet>,
    set_filter: Entity<InputState>,
    /// The sets that match `set_filter`.
    set_rows: Rc<Vec<CardSet>>,
    set_scroll: UniformListScrollHandle,
    load: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl FilterBar {
    pub fn new(
        search: Entity<SearchView>,
        catalog: Catalog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut input = |placeholder: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let subtype = input("e.g. elf, equipment, aura");
        let text = input("e.g. draw a card");
        let set_filter = input("Find a set by name or code");
        let subscriptions = vec![
            cx.observe_in(&search, window, |this, _, window, cx| this.sync(window, cx)),
            cx.subscribe_in(&subtype, window, |this, input, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.read(cx).value().trim().to_string();
                    this.type_text(move |f| f.subtype = value, window, cx);
                }
            }),
            cx.subscribe_in(&text, window, |this, input, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.read(cx).value().trim().to_string();
                    this.type_text(move |f| f.text = value, window, cx);
                }
            }),
            cx.subscribe(&set_filter, |this: &mut Self, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.filter_sets(cx);
                }
            }),
            Revision::on_catalog(cx, Self::load_sets),
        ];
        let mut this = Self {
            catalog,
            search,
            filters: Filters::default(),
            color_mode: ColorMode::default(),
            bound: Bound::default(),
            subtype,
            text,
            sets: Vec::new(),
            set_filter,
            set_rows: Rc::default(),
            set_scroll: UniformListScrollHandle::new(),
            load: None,
            _subscriptions: subscriptions,
        };
        this.load_sets(cx);
        this
    }

    fn load_sets(&mut self, cx: &mut Context<Self>) {
        let catalog = self.catalog.clone();
        self.load = Some(run(
            cx,
            move || catalog.sets(),
            |this, result, cx| match result {
                Ok(sets) => {
                    this.sets = sets;
                    this.filter_sets(cx);
                }
                Err(e) => eprintln!("can't load the sets: {e}"),
            },
        ));
    }

    /// Show the filters of the query in the search box.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let filters = Filters::read(&self.search.read(cx).query(cx));
        if filters == self.filters {
            return;
        }
        if let Some(colors) = filters.colors {
            self.color_mode = colors.mode;
        }
        if let Some(amount) = filters.mana_value {
            self.bound = amount.bound;
        }
        for (input, value) in [
            (&self.subtype, &filters.subtype),
            (&self.text, &filters.text),
        ] {
            // Not the one being typed in: it may have a trailing space.
            input.update(cx, |input, cx| {
                if !input.focus_handle(cx).is_focused(window) && input.value() != value.as_str() {
                    input.set_value(value.clone(), window, cx);
                }
            });
        }
        self.filters = filters;
        cx.notify();
    }

    /// Change the query's filters and search.
    fn edit(
        &mut self,
        change: impl FnOnce(&mut Filters),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(query) = self.edited(change, cx) {
            self.search
                .update(cx, |search, cx| search.set_query(&query, window, cx));
        }
    }

    /// Like [`Self::edit`], but search only after a pause in typing.
    fn type_text(
        &mut self,
        change: impl FnOnce(&mut Filters),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(query) = self.edited(change, cx) {
            self.search
                .update(cx, |search, cx| search.type_query(&query, window, cx));
        }
    }

    /// The query with its filters changed, unless they stay the same. Starts
    /// from the text as it is now, which may be newer than `self.filters`.
    fn edited(&self, change: impl FnOnce(&mut Filters), cx: &App) -> Option<String> {
        let query = self.search.read(cx).query(cx);
        let old = Filters::read(&query);
        let mut new = old.clone();
        change(&mut new);
        (new != old).then(|| new.write(&query))
    }

    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = Filters::clear(&self.search.read(cx).query(cx));
        self.search
            .update(cx, |search, cx| search.set_query(&query, window, cx));
    }

    fn filter_sets(&mut self, cx: &mut Context<Self>) {
        let query = self.set_filter.read(cx).value();
        let browsing = query.trim().is_empty();
        let mut rows: Vec<CardSet> = self
            .sets
            .iter()
            // Tokens, promos and other companions only when asked for.
            .filter(|s| s.matches(&query) && !(browsing && s.parent_set_code.is_some()))
            .cloned()
            .collect();
        let code = query.trim().to_lowercase();
        rows.sort_by_key(|s| (s.code != code, s.parent_set_code.is_some()));
        self.set_rows = Rc::new(rows);
        self.set_scroll
            .scroll_to_item(0, gpui_kit::ScrollStrategy::Top);
        cx.notify();
    }

    fn render_colors(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let chosen = self.filters.colors;
        let is_on = |bit: u8| match chosen {
            Some(c) if bit == 0 => c.mask == 0,
            Some(c) => c.mask & bit != 0,
            None => false,
        };
        let ring = theme.ring;
        let buttons: Vec<AnyElement> = COLORS
            .into_iter()
            .map(|(bit, letter, name)| {
                let on = is_on(bit);
                div()
                    .id(ElementId::Name(format!("filter-color-{letter}").into()))
                    .role(Role::Button)
                    .aria_label(name)
                    .test_support()
                    .p(px(2.))
                    .rounded_full()
                    .border_2()
                    .border_color(if on { ring } else { ring.opacity(0.) })
                    .when(!on && chosen.is_some(), |s| s.opacity(0.45))
                    .hover(|s| s.opacity(1.))
                    .cursor_pointer()
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(name).build(window, cx)
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.toggle_color(bit, window, cx);
                    }))
                    .child(mana::symbol(letter, COLOR))
                    .into_any_element()
            })
            .collect();
        let mode = self.color_mode;
        let label = COLOR_MODES
            .iter()
            .find(|(m, ..)| *m == mode)
            .map_or("", |(_, l, _)| l);
        let this = cx.entity().downgrade();
        let mode_button = ui::dropdown("filter-color-mode")
            .ghost()
            .label(label)
            .tooltip("How the colors have to match")
            .dropdown_menu(move |mut menu, _, _| {
                for (m, _, label) in COLOR_MODES {
                    let this = this.clone();
                    menu = menu.item(PopupMenuItem::new(label).checked(m == mode).on_click(
                        move |_, window, cx| {
                            let _ = this.update(cx, |this, cx| {
                                this.color_mode = m;
                                this.edit(
                                    |f| {
                                        if let Some(c) = &mut f.colors {
                                            c.mode = m;
                                        }
                                    },
                                    window,
                                    cx,
                                );
                                cx.notify();
                            });
                        },
                    ));
                }
                menu
            });
        h_flex()
            .flex_none()
            .gap(px(1.))
            .children(buttons)
            .child(mode_button)
            .into_any_element()
    }

    fn toggle_color(&mut self, bit: u8, window: &mut Window, cx: &mut Context<Self>) {
        let mode = self.color_mode;
        self.edit(
            |f| {
                let mask = match f.colors {
                    // Colorless rules out the others.
                    Some(Colors { mask: 0, .. }) if bit == 0 => None,
                    _ if bit == 0 => Some(0),
                    Some(Colors { mask, .. }) => Some(mask ^ bit).filter(|m| *m != 0),
                    None => Some(bit),
                };
                f.colors = mask.map(|mask| Colors {
                    mask,
                    mode: f.colors.map_or(mode, |c| c.mode),
                });
            },
            window,
            cx,
        );
    }

    /// A button that shows its filter's value and opens `content`.
    fn popover(
        &self,
        id: &'static str,
        label: String,
        active: bool,
        width: f32,
        cx: &mut Context<Self>,
        content: impl Fn(&Self, &Entity<PopoverState>, &mut Context<Self>) -> AnyElement + 'static,
    ) -> Popover {
        let this = cx.entity();
        Popover::new(id)
            .trigger(trigger(id, label, active, cx))
            .content(move |_, _, cx| {
                let popover = cx.entity();
                let content = this.update(cx, |this, cx| content(this, &popover, cx));
                div().w(px(width)).child(content)
            })
    }

    fn render_type(&self, cx: &mut Context<Self>) -> AnyElement {
        let f = &self.filters;
        let mut parts = Vec::new();
        if f.legendary {
            parts.push("Legendary".to_string());
        }
        if !f.types.is_empty() {
            let types: Vec<String> = f.types.iter().map(|t| capitalize(t)).collect();
            parts.push(types.join(" or "));
        }
        if !f.subtype.is_empty() {
            parts.push(capitalize(&f.subtype));
        }
        let label = value_label("Type", &parts.join(", "));
        self.popover(
            "filter-type",
            label,
            !parts.is_empty(),
            300.,
            cx,
            |this, _, cx| {
                let f = &this.filters;
                let types = CARD_TYPES.into_iter().map(|t| {
                    chip(
                        format!("filter-type-{t}"),
                        capitalize(t),
                        f.types.contains(&t),
                        cx.listener(move |this, _, window, cx| {
                            this.edit(|f| toggle(&mut f.types, t), window, cx);
                        }),
                    )
                });
                let legendary = chip(
                    "filter-legendary".into(),
                    "Legendary".into(),
                    f.legendary,
                    cx.listener(|this, _, window, cx| {
                        this.edit(|f| f.legendary = !f.legendary, window, cx);
                    }),
                );
                v_flex()
                    .gap_2()
                    .child(ui::section_title("Any of these types", cx))
                    .child(h_flex().flex_wrap().gap_1().children(types))
                    .child(ui::section_title("That are also", cx).pt_1())
                    .child(h_flex().child(legendary))
                    .child(ui::section_title("Subtype", cx).pt_1())
                    .child(ui::text_box(&this.subtype).cleanable(true))
                    .into_any_element()
            },
        )
        .into_any_element()
    }

    fn render_text(&self, cx: &mut Context<Self>) -> AnyElement {
        let text = &self.filters.text;
        let label = value_label("Rules text", text);
        let focus = self.text.read(cx).focus_handle(cx);
        self.popover(
            "filter-text",
            label,
            !text.is_empty(),
            280.,
            cx,
            |this, _, cx| {
                v_flex()
                    .gap_2()
                    .child(ui::section_title("The card's text contains", cx))
                    .child(ui::text_box(&this.text).cleanable(true))
                    .into_any_element()
            },
        )
        .track_focus(&focus)
        .into_any_element()
    }

    fn render_mana_value(&self, cx: &mut Context<Self>) -> AnyElement {
        let value = self.filters.mana_value;
        let shown = value.map(|a| amount_label(a, &a.value.to_string()));
        let label = value_label("Mana value", shown.as_deref().unwrap_or_default());
        self.popover(
            "filter-mv",
            label,
            value.is_some(),
            270.,
            cx,
            |this, _, cx| {
                let value = this.filters.mana_value;
                let bar = cx.entity().downgrade();
                let selected = BOUNDS.iter().position(|b| *b == this.bound).unwrap_or(0);
                let bounds = ui::segmented(
                    "filter-mv-bound",
                    &BOUND_LABELS,
                    selected,
                    move |i, window, cx| {
                        let _ = bar.update(cx, |this, cx| {
                            this.bound = BOUNDS[i];
                            this.edit(
                                |f| {
                                    if let Some(a) = &mut f.mana_value {
                                        a.bound = BOUNDS[i];
                                    }
                                },
                                window,
                                cx,
                            );
                            cx.notify();
                        });
                    },
                    cx,
                );
                let numbers = (0..=MAX_MANA_VALUE).map(|n| {
                    let n = f64::from(n);
                    let on = value.is_some_and(|a| a.value == n);
                    chip(
                        format!("filter-mv-{n}"),
                        n.to_string(),
                        on,
                        cx.listener(move |this, _, window, cx| {
                            let bound = this.bound;
                            this.edit(
                                |f| f.mana_value = (!on).then_some(Amount { bound, value: n }),
                                window,
                                cx,
                            );
                        }),
                    )
                });
                v_flex()
                    .gap_3()
                    .child(h_flex().child(bounds))
                    .child(h_flex().flex_wrap().gap_1().children(numbers))
                    .into_any_element()
            },
        )
        .into_any_element()
    }

    fn render_rarity(&self, cx: &mut Context<Self>) -> AnyElement {
        let chosen: Vec<&str> = RARITIES
            .iter()
            .filter(|(r, _)| self.filters.rarities.contains(r))
            .map(|(_, l)| *l)
            .collect();
        let label = value_label("Rarity", &chosen.join(" or "));
        self.popover(
            "filter-rarity",
            label,
            !chosen.is_empty(),
            300.,
            cx,
            |this, _, cx| {
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .children(RARITIES.into_iter().map(|(rarity, label)| {
                        chip(
                            format!("filter-rarity-{label}"),
                            label.into(),
                            this.filters.rarities.contains(&rarity),
                            cx.listener(move |this, _, window, cx| {
                                this.edit(|f| toggle(&mut f.rarities, rarity), window, cx);
                            }),
                        )
                    }))
                    .into_any_element()
            },
        )
        .into_any_element()
    }

    fn render_format(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.filters.format;
        let name = current.map(|f| format::display_name(f).unwrap_or(f));
        let this = cx.entity().downgrade();
        trigger(
            "filter-format",
            value_label("Format", name.unwrap_or_default()),
            current.is_some(),
            cx,
        )
        .dropdown_menu(move |menu, _, _| {
            let this = this.clone();
            ui::format_menu(menu, current, "Any format", move |key, window, cx| {
                let _ = this.update(cx, |this, cx| this.edit(|f| f.format = key, window, cx));
            })
        })
        .into_any_element()
    }

    fn render_price(&self, cx: &mut Context<Self>) -> AnyElement {
        let market = Preferences::current(cx).marketplace;
        let filter = self.filters.price(market);
        let label = filter.map_or_else(String::new, |(currency, a)| price_label(currency, a));
        // One in the other currency isn't any of these.
        let currency = market.currency();
        let current = filter.filter(|(c, _)| *c == currency).map(|(_, a)| a);
        let this = cx.entity().downgrade();
        trigger(
            "filter-price",
            value_label("Price", &label),
            filter.is_some(),
            cx,
        )
        .dropdown_menu(move |mut menu, _, _| {
            let mut last = None;
            let choices = PRICES
                .into_iter()
                .map(|(bound, value)| Some(Amount { bound, value }));
            for choice in choices.chain([None]) {
                let bound = choice.map(|a| a.bound);
                if last.is_some_and(|last| last != bound) {
                    menu = menu.separator();
                }
                last = Some(bound);
                let this = this.clone();
                menu = menu.item(
                    PopupMenuItem::new(
                        choice.map_or("Any price".into(), |a| price_label(currency, a)),
                    )
                    .checked(choice == current && choice.is_some() == filter.is_some())
                    .on_click(move |_, window, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.edit(|f| f.set_price(market, choice), window, cx)
                        });
                    }),
                );
            }
            menu
        })
        .into_any_element()
    }

    fn render_sort(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.filters.sort;
        let sorts = sorts(Preferences::current(cx).marketplace);
        let label = sorts
            .iter()
            .find(|(s, _)| *s == current)
            .map_or("Custom", |(_, l)| l);
        let this = cx.entity().downgrade();
        trigger("filter-sort", format!("Sort: {label}"), false, cx)
            .dropdown_menu(move |mut menu, _, _| {
                for (sort, label) in sorts {
                    let this = this.clone();
                    menu = menu.item(PopupMenuItem::new(label).checked(sort == current).on_click(
                        move |_, window, cx| {
                            let _ = this
                                .update(cx, |this, cx| this.edit(|f| f.sort = sort, window, cx));
                        },
                    ));
                }
                menu
            })
            .into_any_element()
    }

    fn render_set(&self, cx: &mut Context<Self>) -> AnyElement {
        let name = self.filters.set.as_ref().map(|code| {
            self.sets
                .iter()
                .find(|s| s.code == *code)
                .map_or_else(|| code.to_uppercase(), |s| s.name.clone())
        });
        let label = value_label("Set", name.as_deref().unwrap_or_default());
        let focus = self.set_filter.read(cx).focus_handle(cx);
        self.popover(
            "filter-set",
            label,
            name.is_some(),
            340.,
            cx,
            Self::render_set_picker,
        )
        .track_focus(&focus)
        .into_any_element()
    }

    fn render_set_picker(
        &self,
        popover: &Entity<PopoverState>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let rows = self.set_rows.clone();
        let list = if rows.is_empty() {
            div()
                .p_2()
                .text_sm()
                .text_color(muted)
                .child(if self.sets.is_empty() {
                    "The catalog has no set list yet."
                } else {
                    "No sets match."
                })
                .into_any_element()
        } else {
            let popover = popover.clone();
            uniform_list(
                "filter-set-rows",
                rows.len(),
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    range
                        .filter_map(|i| rows.get(i))
                        .map(|set| this.render_set_row(set, &popover, cx))
                        .collect()
                }),
            )
            .track_scroll(&self.set_scroll)
            .h(px(SET_ROW * 10.))
            .into_any_element()
        };
        let any = self.filters.set.is_some().then(|| {
            let popover = popover.clone();
            Button::new("filter-set-any")
                .ghost()
                .small()
                .label("Any set")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.edit(|f| f.set = None, window, cx);
                    popover.update(cx, |p, cx| p.dismiss(window, cx));
                }))
        });
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .child(ui::text_box(&self.set_filter).cleanable(true)),
                    )
                    .children(any),
            )
            .child(list)
            .into_any_element()
    }

    fn render_set_row(
        &self,
        set: &CardSet,
        popover: &Entity<PopoverState>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let selected = self.filters.set.as_deref() == Some(set.code.as_str());
        let code = set.code.clone();
        let popover = popover.clone();
        let year = set.released_at.as_deref().and_then(|d| d.get(..4));
        h_flex()
            .id(ElementId::Name(format!("filter-set-{}", set.code).into()))
            .role(Role::ListBoxOption)
            .aria_label(set.name.clone())
            .test_support()
            .w_full()
            .h(px(SET_ROW))
            .px_2()
            .gap_2()
            .rounded(theme.radius)
            .text_sm()
            .when(selected, |s| s.bg(theme.secondary))
            .hover(|s| s.bg(theme.secondary_hover))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| {
                let code = code.clone();
                this.edit(|f| f.set = Some(code), window, cx);
                popover.update(cx, |p, cx| p.dismiss(window, cx));
            }))
            .child(div().flex_1().min_w_0().truncate().child(set.name.clone()))
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(match year {
                        Some(year) => format!("{} · {year}", set.code.to_uppercase()),
                        None => set.code.to_uppercase(),
                    }),
            )
            .into_any_element()
    }
}

impl Render for FilterBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let clear = self.filters.any().then(|| {
            Button::new("filter-clear")
                .ghost()
                .small()
                .icon(IconName::Close)
                .label("Clear filters")
                .on_click(cx.listener(|this, _, window, cx| this.clear(window, cx)))
        });
        h_flex()
            .w_full()
            .flex_none()
            .flex_wrap()
            .px(px(card_grid::PADDING))
            .py_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(self.render_colors(cx))
            .child(self.render_type(cx))
            .child(self.render_mana_value(cx))
            .child(self.render_text(cx))
            .child(self.render_rarity(cx))
            .child(self.render_format(cx))
            .child(self.render_set(cx))
            .child(self.render_price(cx))
            .children(clear)
            .child(div().ml_auto().child(self.render_sort(cx)))
    }
}

/// The button of one filter, highlighted when it's in use.
fn trigger(id: &'static str, label: String, active: bool, cx: &App) -> Button {
    ui::dropdown(SharedString::from(format!("{id}-button")))
        .outline()
        .when(active, |b| b.border_color(preferences::outline(cx)))
        .label(label)
}

/// A choice that can be switched on and off.
fn chip(
    id: String,
    label: String,
    on: bool,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    Button::new(SharedString::from(id))
        .small()
        .map(|b| if on { b.primary() } else { b.outline() })
        .toggled(on)
        .label(label)
        .on_click(on_click)
}

fn toggle<T: PartialEq>(list: &mut Vec<T>, item: T) {
    match list.iter().position(|i| *i == item) {
        Some(i) => {
            list.remove(i);
        }
        None => list.push(item),
    }
}

/// `Type`, or `Type: Creature` with a value (shortened if it's long).
fn value_label(name: &str, value: &str) -> String {
    const MAX: usize = 28;
    if value.is_empty() {
        name.to_string()
    } else if value.chars().count() > MAX {
        let short: String = value.chars().take(MAX - 1).collect();
        format!("{name}: {}…", short.trim_end())
    } else {
        format!("{name}: {value}")
    }
}

fn amount_label(amount: Amount, value: &str) -> String {
    match amount.bound {
        Bound::Exactly => value.to_string(),
        Bound::AtMost => format!("{value} or less"),
        Bound::AtLeast => format!("{value} or more"),
    }
}

fn price_label(currency: Currency, amount: Amount) -> String {
    let value = ui::money(currency, amount.value);
    // Whole amounts are shorter without cents.
    let value = value.replace(".00", "");
    amount_label(amount, &value)
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
    use gpui_kit::{AnyWindowHandle, TestAppContext, WindowOptions};

    use super::*;

    struct Page {
        search: Entity<SearchView>,
        filters: Entity<FilterBar>,
    }

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            v_flex().size_full().child(self.filters.clone())
        }
    }

    struct Ui<'a> {
        cx: &'a mut TestAppContext,
        window: AnyWindowHandle,
        search: Entity<SearchView>,
    }

    impl Ui<'_> {
        fn settle(&mut self) {
            self.cx.executor().advance_clock(Duration::from_millis(500));
            self.cx.run_until_parked();
            self.window
                .update(self.cx, |_, window, cx| window.render_frame(cx))
                .unwrap();
        }

        fn click(&mut self, id: &str) {
            let id = SharedString::from(id.to_string());
            self.window
                .update(self.cx, |_, window, cx| window.click(id, cx))
                .unwrap();
            self.settle();
        }

        fn click_label(&mut self, label: &str) {
            self.window
                .update(self.cx, |_, window, cx| {
                    let at = window.find_by_label(label).bounds().center();
                    window.drag(at, at, cx);
                })
                .unwrap();
            self.settle();
        }

        fn input(&mut self, text: &str) {
            for c in text.chars() {
                self.window
                    .update(self.cx, |_, window, cx| window.input(&c.to_string(), cx))
                    .unwrap();
                self.settle();
            }
        }

        fn press(&mut self, key: &str) {
            self.window
                .update(self.cx, |_, window, cx| window.press(key, cx))
                .unwrap();
            self.settle();
        }

        fn set_query(&mut self, query: &str) {
            let search = self.search.clone();
            self.window
                .update(self.cx, |_, window, cx| {
                    search.update(cx, |s, cx| s.set_query(query, window, cx))
                })
                .unwrap();
            self.settle();
        }

        fn query(&mut self) -> String {
            let search = self.search.clone();
            self.cx.update(|cx| search.read(cx).query(cx).to_string())
        }
    }

    fn open(cx: &mut TestAppContext) -> Ui<'_> {
        let conn = scrollrack_core::db::open_in_memory().unwrap();
        conn.execute_batch(
            "INSERT INTO sets (code, name, set_type, released_at, parent_set_code, digital, card_count)
             VALUES ('mh3', 'Modern Horizons 3', 'draft_innovation', '2024-06-14', NULL, 0, 500),
                    ('tmh3', 'Modern Horizons 3 Tokens', 'token', '2024-06-14', 'mh3', 0, 30),
                    ('dmu', 'Dominaria United', 'expansion', '2022-09-09', NULL, 0, 400);",
        )
        .unwrap();
        let catalog = Catalog::from_connection(conn);
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::user_data::init(cx);
        });
        let opening = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                let search = cx.new(|cx| SearchView::new(catalog.clone(), window, cx));
                let filters =
                    cx.new(|cx| FilterBar::new(search.clone(), catalog.clone(), window, cx));
                cx.new(|_| Page { search, filters })
            })
        });
        cx.run_until_parked();
        let (window, page) = futures::FutureExt::now_or_never(opening).unwrap().unwrap();
        let search = cx.update(|cx| page.read(cx).search.clone());
        let mut ui = Ui { cx, window, search };
        ui.settle();
        ui
    }

    #[gpui_kit::test]
    fn clicks_edit_the_query(cx: &mut TestAppContext) {
        let mut ui = open(cx);
        ui.set_query("dragon");

        ui.click("filter-color-R");
        ui.click("filter-color-G");
        assert_eq!(ui.query(), "dragon c:rg");
        ui.click("filter-color-C");
        assert_eq!(ui.query(), "dragon c:c");
        ui.click("filter-color-C");

        ui.click("filter-type-button");
        ui.click("filter-type-creature");
        ui.click("filter-type-artifact");
        ui.click("filter-legendary");
        assert_eq!(ui.query(), "dragon (t:creature or t:artifact) t:legendary");
        ui.click("filter-type-artifact");
        ui.press("escape");
        assert_eq!(ui.query(), "dragon t:creature t:legendary");

        ui.click("filter-mv-button");
        ui.click("filter-mv-3");
        assert_eq!(ui.query(), "dragon t:creature t:legendary mv=3");
        ui.click("filter-mv-3");
        ui.press("escape");
        assert_eq!(ui.query(), "dragon t:creature t:legendary");

        ui.click("filter-clear");
        assert_eq!(ui.query(), "dragon");
    }

    #[gpui_kit::test]
    fn typing_in_a_filter(cx: &mut TestAppContext) {
        let mut ui = open(cx);
        ui.click("filter-text-button");
        // A space at the end of what's typed so far must survive.
        ui.input("draw a card");
        assert_eq!(ui.query(), r#"o:"draw a card""#);
        ui.press("escape");

        ui.click("filter-set-button");
        ui.input("horizons");
        ui.click_label("Modern Horizons 3");
        assert_eq!(ui.query(), r#"o:"draw a card" set:mh3"#);
    }

    #[gpui_kit::test]
    fn follows_the_query(cx: &mut TestAppContext) {
        let mut ui = open(cx);
        ui.set_query("c:r r>=rare mv<=2 set:dmu order:usd");
        ui.window
            .update(ui.cx, |_, window, _| {
                for label in [
                    "Mana value: 2 or less",
                    "Rarity",
                    "Set: Dominaria United",
                    "Sort: Price, high to low",
                ] {
                    window.find_by_label(label);
                }
            })
            .unwrap();
    }
}

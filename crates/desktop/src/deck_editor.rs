//! One deck: its cards grouped by board (and by type in the main deck), with
//! quantity controls, have/need counts from the collection, legality issues,
//! a mana curve, the total price, export, and a search box to add cards.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div, px,
};
use mooligan_core::decklist::Style;
use mooligan_core::decks::DeckCard;
use mooligan_core::model::{Board, CardSummary};

use crate::catalog::{Catalog, SearchError};
use crate::dialogs::{self, ImportTarget};
use crate::mana;
use crate::ui::{self, TypeGroup};
use crate::user_data::{DeckPage, Revision, UserData, run, run_in, write_in};

const DEBOUNCE: Duration = Duration::from_millis(150);
const SIDEBAR_WIDTH: f32 = 320.;
/// Search results shown in the add-cards list.
const MAX_RESULTS: usize = 60;
/// Mana curve buckets: 0 through 6, then 7+.
const CURVE_BUCKETS: usize = 8;

pub enum EditorEvent {
    Back,
    /// Show a card in the detail panel; `slot` is the deck slot it came from.
    OpenCard {
        card_id: String,
        slot: Option<(String, Board)>,
    },
}

enum State {
    Loading,
    Loaded(Rc<DeckPage>),
    Deleted,
    Failed(SharedString),
}

enum Results {
    Idle,
    Cards(Arc<[CardSummary]>, bool),
    Error(SharedString),
}

pub struct DeckEditor {
    user: UserData,
    catalog: Catalog,
    deck_id: String,
    state: State,
    revision: Revision,
    load: Option<Task<()>>,
    search: Entity<InputState>,
    results: Results,
    debounce: Option<Task<()>>,
    search_task: Option<Task<()>>,
    /// Where cards from the search list go.
    add_board: Board,
    selected: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<EditorEvent> for DeckEditor {}

impl DeckEditor {
    pub fn new(
        user: UserData,
        catalog: Catalog,
        deck_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Add cards: name or search, e.g. t:goblin c:r")
        });
        let subscriptions = vec![
            cx.subscribe_in(&search, window, Self::on_search_event),
            cx.observe(&Revision::global(cx), |this: &mut Self, revision, cx| {
                let current = *revision.read(cx);
                if current != this.revision {
                    this.revision = current;
                    this.reload(cx);
                }
            }),
        ];
        let mut this = Self {
            user,
            catalog,
            deck_id,
            state: State::Loading,
            revision: Revision::current(cx),
            load: None,
            search,
            results: Results::Idle,
            debounce: None,
            search_task: None,
            add_board: Board::Main,
            selected: None,
            _subscriptions: subscriptions,
        };
        this.reload(cx);
        this
    }

    pub fn deck_id(&self) -> &str {
        &self.deck_id
    }

    pub fn set_selected(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.selected = id;
        cx.notify();
    }

    /// The shown deck's name and number of main deck cards.
    #[cfg(test)]
    pub fn shown(&self) -> Option<(String, u32)> {
        match &self.state {
            State::Loaded(page) => {
                Some((page.list.deck.name.clone(), page.list.count(Board::Main)))
            }
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn search_box(&self) -> Entity<InputState> {
        self.search.clone()
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let user = self.user.clone();
        let id = self.deck_id.clone();
        self.load = Some(run(
            cx,
            move || user.deck_page(&id),
            |this, result, cx| {
                this.state = match result {
                    Ok(Some(page)) => {
                        // A commander deck adds its commander first.
                        if let State::Loading = this.state
                            && page.list.count(Board::Commander) == 0
                            && is_commander_format(page.list.deck.format.as_deref())
                        {
                            this.add_board = Board::Commander;
                        }
                        State::Loaded(Rc::new(page))
                    }
                    Ok(None) => State::Deleted,
                    Err(e) => State::Failed(e.into()),
                };
                cx.notify();
            },
        ));
    }

    fn on_search_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self.debounce = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(DEBOUNCE).await;
                    let _ = this.update(cx, |this, cx| this.run_search(cx));
                }));
            }
            InputEvent::PressEnter { .. } => {
                self.debounce = None;
                self.run_search(cx);
            }
            InputEvent::Focus | InputEvent::Blur => {}
        }
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().to_string();
        if query.trim().is_empty() {
            self.search_task = None;
            self.results = Results::Idle;
            cx.notify();
            return;
        }
        let catalog = self.catalog.clone();
        self.search_task = Some(run(
            cx,
            move || catalog.search(&query),
            |this, result, cx| {
                this.results = match result {
                    Ok(r) => {
                        let more = r.truncated || r.cards.len() > MAX_RESULTS;
                        let cards: Arc<[CardSummary]> =
                            r.cards.iter().take(MAX_RESULTS).cloned().collect();
                        Results::Cards(cards, more)
                    }
                    Err(SearchError::Parse { message, .. }) => Results::Error(message.into()),
                    Err(SearchError::Other(e)) => Results::Error(e.into()),
                };
                cx.notify();
            },
        ));
    }

    /// Run a deck write in the background; every view showing decks reloads
    /// afterwards.
    fn write(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&UserData, &str) -> Result<(), String> + Send + 'static,
    ) {
        let user = self.user.clone();
        let id = self.deck_id.clone();
        write_in(
            window,
            cx,
            Revision::decks_changed,
            move || work(&user, &id),
            |_, result, window, cx| {
                if let Err(e) = result {
                    ui::notify_error(e, window, cx);
                }
            },
        );
    }

    fn add(
        &mut self,
        board: Board,
        card_id: String,
        delta: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.write(window, cx, move |user, deck| {
            user.add_to_deck(deck, board, &card_id, delta).map(drop)
        });
    }

    fn move_to(
        &mut self,
        card: &DeckCard,
        to: Board,
        quantity: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (card_id, from) = (card.card_id.clone(), card.board);
        self.write(window, cx, move |user, deck| {
            user.move_card(deck, &card_id, from, to, quantity)
        });
    }

    fn remove(&mut self, card: &DeckCard, window: &mut Window, cx: &mut Context<Self>) {
        let (card_id, board) = (card.card_id.clone(), card.board);
        self.write(window, cx, move |user, deck| {
            user.set_deck_quantity(deck, board, &card_id, 0)
        });
    }

    fn set_format(
        &mut self,
        format: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.write(window, cx, move |user, deck| {
            user.set_deck_format(deck, format).map(drop)
        });
    }

    pub(crate) fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Loaded(page) = &self.state else {
            return;
        };
        let this = cx.entity().downgrade();
        let shown = page.list.deck.name.clone();
        dialogs::open_name_dialog(
            "Rename deck",
            "Rename",
            &page.list.deck.name,
            None,
            window,
            cx,
            move |name, _, window, cx| {
                // Writing the old name back could undo a rename that came in
                // from another device.
                if name == shown {
                    return;
                }
                let _ = this.update(cx, |this, cx| {
                    this.write(window, cx, move |user, deck| {
                        user.rename_deck(deck, &name).map(drop)
                    })
                });
            },
        );
    }

    fn duplicate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Loaded(page) = &self.state else {
            return;
        };
        let this = cx.entity().downgrade();
        dialogs::open_name_dialog(
            "Duplicate deck",
            "Duplicate",
            &format!("{} (copy)", page.list.deck.name),
            None,
            window,
            cx,
            move |name, _, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.write(window, cx, move |user, deck| {
                        user.duplicate_deck(deck, &name).map(drop)
                    })
                });
            },
        );
    }

    pub(crate) fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Loaded(page) = &self.state else {
            return;
        };
        let this = cx.entity().downgrade();
        dialogs::confirm(
            format!("Delete “{}”?", page.list.deck.name),
            "The deck and its card list will be deleted.",
            "Delete",
            window,
            cx,
            move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.write(window, cx, |user, deck| user.delete_deck(deck));
                    cx.emit(EditorEvent::Back);
                });
            },
        );
    }

    fn replace_from_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Loaded(page) = &self.state else {
            return;
        };
        let target = ImportTarget::Deck {
            id: self.deck_id.clone(),
            name: page.list.deck.name.clone(),
        };
        dialogs::open_import(self.user.clone(), target, window, cx, |_, _, _| {});
    }

    fn export(&mut self, style: Style, window: &mut Window, cx: &mut Context<Self>) {
        let user = self.user.clone();
        let id = self.deck_id.clone();
        run_in(
            window,
            cx,
            move || user.export_deck(&id, style),
            move |_, result, window, cx| match result {
                Ok(exported) => {
                    let what = match style {
                        Style::Arena => "the Arena list",
                        Style::Mtgo => "the MTGO list",
                    };
                    ui::copy_to_clipboard(exported.text, what, window, cx);
                    if !exported.missing.is_empty() {
                        ui::notify_error(
                            format!(
                                "{} left out: not in the catalog",
                                ui::plural(exported.missing.len() as u32, "card was", "cards were")
                            ),
                            window,
                            cx,
                        );
                    }
                }
                Err(e) => ui::notify_error(e, window, cx),
            },
        )
        .detach();
    }

    fn open_card(
        &mut self,
        card_id: String,
        slot: Option<(String, Board)>,
        cx: &mut Context<Self>,
    ) {
        self.selected = Some(card_id.clone());
        cx.emit(EditorEvent::OpenCard { card_id, slot });
        cx.notify();
    }

    // Rendering.

    fn render_header(&self, page: &DeckPage, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let list = &page.list;
        let format = list.deck.format.clone();
        let main = list.count(Board::Main) + list.count(Board::Commander);
        let side = list.count(Board::Sideboard);
        let price: f64 = list
            .cards
            .iter()
            .filter(|c| c.board != Board::Maybe)
            .filter_map(|c| Some(f64::from(c.quantity) * c.card.as_ref()?.prices.usd?))
            .sum();
        let mut counts = vec![ui::plural(main, "card", "cards")];
        if side > 0 {
            counts.push(format!("{side} sideboard"));
        }
        let maybe = list.count(Board::Maybe);
        if maybe > 0 {
            counts.push(format!("{maybe} maybe"));
        }
        let this = cx.entity().downgrade();
        let format_button = Button::new("deck-format")
            .outline()
            .small()
            .label(ui::format_name(format.as_deref()))
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                let this = this.clone();
                let format = format.clone();
                ui::format_menu(
                    menu,
                    format.as_deref(),
                    "No format",
                    move |key, window, cx| {
                        let _ = this.update(cx, |this, cx| this.set_format(key, window, cx));
                    },
                )
            });
        let this = cx.entity().downgrade();
        let export = Button::new("deck-export")
            .outline()
            .small()
            .icon(IconName::Copy)
            .label("Export")
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                let item = |label: &'static str, style: Style| {
                    let this = this.clone();
                    PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        let _ = this.update(cx, |this, cx| this.export(style, window, cx));
                    })
                };
                menu.item(item("Copy as Arena list", Style::Arena))
                    .item(item("Copy as MTGO list", Style::Mtgo))
            });
        let this = cx.entity().downgrade();
        let more = Button::new("deck-more")
            .ghost()
            .small()
            .icon(IconName::Ellipsis)
            .dropdown_menu(move |menu, _, _| {
                let item = |label: &'static str,
                                action: fn(
                        &mut DeckEditor,
                        &mut Window,
                        &mut Context<DeckEditor>,
                    )| {
                        let this = this.clone();
                        PopupMenuItem::new(label).on_click(move |_, window, cx| {
                            let _ = this.update(cx, |this, cx| action(this, window, cx));
                        })
                    };
                menu.item(item("Rename…", Self::rename))
                    .item(item("Duplicate…", Self::duplicate))
                    .item(item("Replace from text…", Self::replace_from_text))
                    .separator()
                    .item(item("Delete deck…", Self::delete))
            });

        h_flex()
            .px_4()
            .py_3()
            .gap_3()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(
                Button::new("deck-back")
                    .ghost()
                    .small()
                    .icon(IconName::ArrowLeft)
                    .label("Decks")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(EditorEvent::Back))),
            )
            .child(
                v_flex()
                    .min_w_0()
                    .flex_1()
                    .gap(px(2.))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .id("deck-title")
                                    .text_lg()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .cursor_pointer()
                                    .tooltip(|window, cx| Tooltip::new("Rename").build(window, cx))
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.rename(window, cx)),
                                    )
                                    .child(list.deck.name.clone()),
                            )
                            .child(legality_badge(page, cx)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("{} · {}", counts.join(" · "), ui::usd(price))),
                    ),
            )
            .child(mana_curve(&list.cards, cx))
            .child(format_button)
            .child(export)
            .child(more)
            .into_any_element()
    }

    fn render_cards(&mut self, page: &Rc<DeckPage>, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let cards = &page.list.cards;
        if cards.is_empty() {
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .p_6()
                .child(div().font_weight(FontWeight::SEMIBOLD).child("This deck is empty"))
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .text_center()
                        .child("Search for cards on the right to add them, or replace the deck from a pasted list."),
                )
                .into_any_element();
        }

        // Copies of each Oracle card across the counted boards (for have/need).
        let mut need: HashMap<&str, u32> = HashMap::new();
        for c in cards.iter().filter(|c| c.board != Board::Maybe) {
            *need.entry(c.oracle_id.as_str()).or_default() += c.quantity;
        }
        // Legality messages per card.
        let mut problems: HashMap<String, Vec<String>> = HashMap::new();
        for issue in &page.issues {
            if let Some(key) = issue.card_id.clone().or_else(|| issue.oracle_id.clone()) {
                problems.entry(key).or_default().push(issue.message.clone());
            }
        }

        let mut sections = v_flex().gap_4().px_4().py_3().w_full().max_w(px(760.));
        for board in Board::ALL {
            let on_board: Vec<&DeckCard> = cards.iter().filter(|c| c.board == board).collect();
            if on_board.is_empty() {
                continue;
            }
            let total: u32 = on_board.iter().map(|c| c.quantity).sum();
            let mut section = v_flex().gap_1().child(
                h_flex()
                    .gap_2()
                    .items_baseline()
                    .pb_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(board.display_name()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(total.to_string()),
                    ),
            );
            if board == Board::Main {
                let mut groups: Vec<(TypeGroup, Vec<&DeckCard>)> = Vec::new();
                for card in on_board {
                    let group =
                        TypeGroup::of(card.card.as_ref().and_then(|c| c.type_line.as_deref()));
                    match groups.iter_mut().find(|(g, _)| *g == group) {
                        Some((_, list)) => list.push(card),
                        None => groups.push((group, vec![card])),
                    }
                }
                groups.sort_by_key(|(g, _)| *g);
                for (group, list) in groups {
                    let n: u32 = list.iter().map(|c| c.quantity).sum();
                    section = section.child(
                        div()
                            .pt_2()
                            .pb(px(2.))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child(format!("{} ({n})", group.label())),
                    );
                    for card in list {
                        section = section.child(self.render_row(card, page, &need, &problems, cx));
                    }
                }
            } else {
                for card in on_board {
                    section = section.child(self.render_row(card, page, &need, &problems, cx));
                }
            }
            sections = sections.child(section);
        }
        div()
            .id("deck-cards")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .child(sections)
            .into_any_element()
    }

    fn render_row(
        &self,
        card: &DeckCard,
        page: &DeckPage,
        need: &HashMap<&str, u32>,
        problems: &HashMap<String, Vec<String>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let row_id = format!("{}-{}", card.board.as_str(), card.card_id);
        let name = card
            .card
            .as_ref()
            .map_or_else(|| "Unknown card".to_string(), |c| c.name.clone());
        let selected = self.selected.as_deref() == Some(card.card_id.as_str());
        let messages: Vec<String> = problems
            .get(&card.card_id)
            .or_else(|| problems.get(&card.oracle_id))
            .cloned()
            .unwrap_or_default();
        let has_problem = !messages.is_empty();

        let owned = page.owned.get(&card.oracle_id).copied().unwrap_or(0);
        let needed = need
            .get(card.oracle_id.as_str())
            .copied()
            .unwrap_or(card.quantity)
            .max(1);
        let (owned_fg, owned_bg) = if owned >= needed {
            (theme.success, theme.success.opacity(0.12))
        } else if owned > 0 {
            (theme.warning, theme.warning.opacity(0.14))
        } else {
            (theme.muted_foreground, theme.muted)
        };
        let owned_tip: SharedString = if card.board == Board::Maybe {
            format!("You own {owned}").into()
        } else {
            format!("You own {owned} of the {needed} this deck uses").into()
        };

        let open_id = card.card_id.clone();
        let slot = (card.card_id.clone(), card.board);
        let (inc_id, dec_id) = (card.card_id.clone(), card.card_id.clone());
        let board = card.board;
        let menu_card = card.clone();
        let this = cx.entity().downgrade();

        h_flex()
            .id(ElementId::Name(format!("row-{row_id}").into()))
            .group("deck-row")
            .h(px(30.))
            .px_2()
            .gap_2()
            .rounded(theme.radius)
            .text_sm()
            .when(selected, |s| s.bg(theme.secondary))
            .hover(|s| s.bg(theme.secondary_hover))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_card(open_id.clone(), Some(slot.clone()), cx)
            }))
            .child(
                div()
                    .w(px(22.))
                    .flex_none()
                    .text_right()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(card.quantity.to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(has_problem, |s| s.text_color(theme.danger))
                    .child(name),
            )
            .when(has_problem, |row| {
                let tip: SharedString = messages.join("\n").into();
                row.child(
                    div()
                        .id(ElementId::Name(format!("issue-{row_id}").into()))
                        .flex_none()
                        .text_color(theme.danger)
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .child(IconName::TriangleAlert),
                )
            })
            .children(
                card.card
                    .as_ref()
                    .and_then(|c| c.mana_cost.as_deref())
                    .filter(|c| !c.is_empty())
                    .map(|cost| mana::mana_cost(cost, cx)),
            )
            .child(
                div()
                    .id(ElementId::Name(format!("owned-{row_id}").into()))
                    .flex_none()
                    .w(px(44.))
                    .py(px(1.))
                    .rounded(px(4.))
                    .bg(owned_bg)
                    .text_color(owned_fg)
                    .text_xs()
                    .text_center()
                    .tooltip(move |window, cx| Tooltip::new(owned_tip.clone()).build(window, cx))
                    .child(if board == Board::Maybe {
                        owned.to_string()
                    } else {
                        format!("{owned}/{needed}")
                    }),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap(px(1.))
                    .child(
                        ui::icon_button(
                            ElementId::Name(format!("dec-{row_id}").into()),
                            IconName::Minus,
                        )
                        .tooltip("Remove one")
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.add(board, dec_id.clone(), -1, window, cx)
                            },
                        )),
                    )
                    .child(
                        ui::icon_button(
                            ElementId::Name(format!("inc-{row_id}").into()),
                            IconName::Plus,
                        )
                        .tooltip("Add one")
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.add(board, inc_id.clone(), 1, window, cx)
                            },
                        )),
                    )
                    .child(
                        ui::icon_button(
                            ElementId::Name(format!("menu-{row_id}").into()),
                            IconName::Ellipsis,
                        )
                        .dropdown_menu(move |menu, _, _| row_menu(menu, &this, &menu_card)),
                    ),
            )
            .into_any_element()
    }

    fn render_sidebar(&mut self, page: &DeckPage, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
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
            .border_l_1()
            .border_color(theme.border)
            .bg(theme.sidebar)
            .child(self.render_legality(page, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_2()
                    .p_3()
                    .child(ui::section_title("Add cards", cx))
                    .child(Input::new(&self.search).small().cleanable(true))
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
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(results),
                    ),
            )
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
                    .child(div().text_sm().truncate().child(card.name.clone()))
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
                    .outline()
                    .tooltip(format!("Add to {}", board.display_name().to_lowercase()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.add(board, add_id.clone(), 1, window, cx)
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
                .child("Pick a format to check this deck's legality.")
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
            .p_3()
            .border_b_1()
            .border_color(theme.border)
            .child(ui::section_title(
                match page.issues.len() {
                    0 => "Legality".to_string(),
                    n => format!("Legality · {}", ui::plural(n as u32, "issue", "issues")),
                },
                cx,
            ))
            .child(body)
            .into_any_element()
    }
}

/// The ⋯ menu of a deck row: move between boards, remove.
fn row_menu(
    menu: PopupMenu,
    this: &gpui_kit::WeakEntity<DeckEditor>,
    card: &DeckCard,
) -> PopupMenu {
    let item = |label: String, to: Board, quantity: u32| {
        let this = this.clone();
        let card = card.clone();
        PopupMenuItem::new(label).on_click(move |_, window, cx| {
            let _ = this.update(cx, |this, cx| this.move_to(&card, to, quantity, window, cx));
        })
    };
    let mut menu = menu;
    for to in [
        Board::Main,
        Board::Sideboard,
        Board::Maybe,
        Board::Commander,
        Board::Companion,
    ] {
        if to == card.board {
            continue;
        }
        let name = match to {
            Board::Main => "main deck",
            Board::Sideboard => "sideboard",
            Board::Maybe => "maybeboard",
            Board::Commander => "commander",
            Board::Companion => "companion",
        };
        if card.quantity > 1 && matches!(to, Board::Main | Board::Sideboard) {
            menu = menu.item(item(format!("Move one to {name}"), to, 1));
            menu = menu.item(item(format!("Move all to {name}"), to, card.quantity));
        } else {
            menu = menu.item(item(format!("Move to {name}"), to, card.quantity));
        }
    }
    let remove = {
        let this = this.clone();
        let card = card.clone();
        PopupMenuItem::new("Remove from deck").on_click(move |_, window, cx| {
            let _ = this.update(cx, |this, cx| this.remove(&card, window, cx));
        })
    };
    menu.separator().item(remove)
}

fn is_commander_format(format: Option<&str>) -> bool {
    format
        .and_then(mooligan_core::legality::rules)
        .is_some_and(|r| r.commander.is_some())
}

/// "Legal" / "3 issues" next to the deck name.
fn legality_badge(page: &DeckPage, cx: &App) -> AnyElement {
    let theme = cx.theme();
    if page.list.deck.format.is_none() {
        return div().into_any_element();
    }
    let (text, fg) = if page.issues.is_empty() {
        ("Legal".to_string(), theme.success)
    } else {
        (
            ui::plural(page.issues.len() as u32, "issue", "issues"),
            theme.danger,
        )
    };
    div()
        .flex_none()
        .px_2()
        .rounded_full()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .bg(fg.opacity(0.12))
        .text_color(fg)
        .child(text)
        .into_any_element()
}

/// Bars of the main deck's (and commander's) non-land cards by mana value.
fn mana_curve(cards: &[DeckCard], cx: &App) -> AnyElement {
    let theme = cx.theme();
    let mut buckets = [0u32; CURVE_BUCKETS];
    for c in cards
        .iter()
        .filter(|c| matches!(c.board, Board::Main | Board::Commander))
        .filter(|c| {
            TypeGroup::of(c.card.as_ref().and_then(|c| c.type_line.as_deref())) != TypeGroup::Lands
        })
    {
        let i = (c.cmc.max(0.) as usize).min(CURVE_BUCKETS - 1);
        buckets[i] += c.quantity;
    }
    let max = buckets.iter().copied().max().unwrap_or(0).max(1);
    let height = 30.;
    h_flex()
        .id("mana-curve")
        .flex_none()
        .gap(px(3.))
        .items_end()
        .tooltip(move |window, cx| {
            let text = buckets
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    let label = if i == CURVE_BUCKETS - 1 {
                        "7+".to_string()
                    } else {
                        i.to_string()
                    };
                    format!("{label}: {n}")
                })
                .collect::<Vec<_>>()
                .join("  ");
            Tooltip::new(format!("Mana curve (non-land)\n{text}")).build(window, cx)
        })
        .children(buckets.iter().enumerate().map(|(i, &n)| {
            let h = (n as f32 / max as f32) * height;
            v_flex()
                .items_center()
                .gap(px(2.))
                .child(
                    div()
                        .w(px(12.))
                        .h(px(h.max(if n > 0 { 2. } else { 1. })))
                        .rounded_t(px(2.))
                        .bg(if n > 0 {
                            theme.primary.opacity(0.75)
                        } else {
                            theme.border
                        }),
                )
                .child(
                    div()
                        .text_size(px(9.))
                        .line_height(px(10.))
                        .text_color(theme.muted_foreground)
                        .child(if i == CURVE_BUCKETS - 1 {
                            "7+".to_string()
                        } else {
                            i.to_string()
                        }),
                )
        }))
        .into_any_element()
}

impl Render for DeckEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let page = match &self.state {
            State::Loaded(page) => page.clone(),
            State::Loading => return status("Loading deck…", cx),
            State::Deleted => return status("This deck was deleted.", cx),
            State::Failed(e) => return status(format!("Couldn't load this deck: {e}"), cx),
        };
        let _ = theme;
        v_flex()
            .size_full()
            .child(self.render_header(&page, cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(self.render_cards(&page, cx))
                    .child(self.render_sidebar(&page, cx)),
            )
            .into_any_element()
    }
}

fn status(text: impl Into<SharedString>, cx: &mut Context<DeckEditor>) -> AnyElement {
    v_flex()
        .size_full()
        .p_4()
        .gap_3()
        .child(
            Button::new("deck-back")
                .ghost()
                .small()
                .icon(IconName::ArrowLeft)
                .label("Decks")
                .on_click(cx.listener(|_, _, _, cx| cx.emit(EditorEvent::Back))),
        )
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(text.into()),
        )
        .into_any_element()
}

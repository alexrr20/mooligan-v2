//! One deck: its cards in one of several views ([`cards`]), the tokens they
//! need ([`tokens`]) and its primer ([`primer`]), under a [`banner`] and beside
//! its mana curve, legality issues and a search box to add cards ([`sidebar`]).

mod banner;
mod cards;
mod primer;
mod sidebar;
mod tokens;

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, VirtualListScrollHandle, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, DismissEvent, Div, ElementId, Entity, EventEmitter,
    FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Rems,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Svg, Task,
    TestSupportExt as _, Window, div, linear_color_stop, linear_gradient, px, rems, svg,
};
use mooligan_core::decklist::Style;
use mooligan_core::decks::arrange::{GroupBy, Sort, SortBy, TypeGroup};
use mooligan_core::decks::price::DeckPrice;
use mooligan_core::decks::shopping::missing_copies;
use mooligan_core::decks::{DeckCard, Slot};
use mooligan_core::model::{Board, CardSummary, Finish};

use self::banner::Reposition;
use self::cards::{Layout, View};
use self::primer::Draft;
use crate::catalog::{Catalog, SearchError};
use crate::deck_name::DeckNameEdit;
use crate::dialogs::{self, ImportTarget};
use crate::image_cache::{ImageStore, LruImageCache};
use crate::preferences::{self, Preferences};
use crate::shopping_dialog;
use crate::ui;
use crate::user_data::{DeckPage, Revision, UserData, run, run_in, write_in};

const DEBOUNCE: Duration = Duration::from_millis(150);
const SIDEBAR_WIDTH: f32 = 320.;
/// At the top of what scrolls. No more than the space above its first line,
/// which is all it covers until it's scrolled.
const FADE_HEIGHT: f32 = 12.;
/// Search results shown in the add-cards list.
const MAX_RESULTS: usize = 60;
/// The deck's name, in the header.
const TITLE_SIZE: Rems = rems(2.25);
/// Of the line the title is on, with the buttons beside it.
const TITLE_HEIGHT: f32 = 58.;
/// Of the header with a banner, which fills it.
const HEADER_HEIGHT: f32 = 136.;
/// The widest its box gets while it's being changed.
const RENAME_WIDTH: f32 = 480.;

/// What's shown of a deck.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pane {
    Cards,
    Tokens,
    Primer,
}

impl Pane {
    const ALL: [Pane; 3] = [Pane::Cards, Pane::Tokens, Pane::Primer];

    fn label(self) -> &'static str {
        match self {
            Pane::Cards => "Cards",
            Pane::Tokens => "Tokens",
            Pane::Primer => "Primer",
        }
    }
}

pub enum EditorEvent {
    Back,
    /// Show a card in the detail panel; `slot` is the deck slot it came from.
    OpenCard {
        card_id: String,
        slot: Option<Slot>,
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
    pane: Pane,
    view: View,
    /// The primer, while it's being written.
    draft: Option<Draft>,
    /// The name, while it's being changed.
    renaming: Option<Entity<DeckNameEdit>>,
    /// The banner, while it's being moved.
    moving_banner: Option<Reposition>,
    /// The card under the pointer, shown next to it.
    hovered: Option<Slot>,
    /// Width available to the editor, set by the parent.
    width: Pixels,
    scroll: VirtualListScrollHandle,
    images: Entity<ImageStore>,
    decoded: Entity<LruImageCache>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<EditorEvent> for DeckEditor {}

impl DeckEditor {
    pub fn new(
        user: UserData,
        catalog: Catalog,
        deck_id: String,
        decoded: Entity<LruImageCache>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let images = ImageStore::global(cx);
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Add cards: name or search, e.g. t:goblin c:r")
        });
        let subscriptions = vec![
            cx.subscribe_in(&search, window, Self::on_search_event),
            cx.observe(&images, |_, _, cx| cx.notify()),
            cx.observe(&Revision::global(cx), |this: &mut Self, revision, cx| {
                let current = *revision.read(cx);
                if current != this.revision {
                    this.revision = current;
                    this.reload(cx);
                }
            }),
            preferences::on_marketplace(cx, |this: &mut Self, cx| this.reload(cx)),
            cx.on_release(|this, cx| {
                this.decoded.update(cx, |decoded, _| decoded.reserve(0));
                this.keep_draft(cx);
            }),
            cx.on_app_quit(|this, cx| {
                this.keep_draft(cx);
                async {}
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
            pane: Pane::Cards,
            view: View::default(),
            draft: None,
            renaming: None,
            moving_banner: None,
            hovered: None,
            width: px(800.),
            scroll: VirtualListScrollHandle::new(),
            images,
            decoded,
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

    /// Called by the parent while it renders, so this view is about to
    /// render too; no notify needed.
    pub fn set_width(&mut self, width: Pixels) {
        self.width = width;
    }

    /// Show decks this way from now on.
    fn set_view(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        if view.layout != self.view.layout {
            self.scroll = VirtualListScrollHandle::new();
            self.decoded.update(cx, |decoded, _| decoded.reserve(0));
        }
        self.view = view;
        self.hovered = None;
        view.queue(&self.user);
        let user = self.user.clone();
        // Not stopped by leaving the deck.
        run_in(
            window,
            cx,
            move || user.save_settings(),
            |_, result, window, cx| {
                if let Err(e) = result {
                    ui::notify_error(e, window, cx);
                }
            },
        )
        .detach();
        cx.notify();
    }

    fn set_pane(&mut self, pane: Pane, cx: &mut Context<Self>) {
        self.pane = pane;
        self.hovered = None;
        cx.notify();
    }

    fn set_hovered(&mut self, slot: Option<Slot>, cx: &mut Context<Self>) {
        if self.hovered != slot {
            self.hovered = slot;
            cx.notify();
        }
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

    /// The shown deck's copies of each type.
    #[cfg(test)]
    pub fn types(&self) -> Vec<(&'static str, u32)> {
        match &self.state {
            State::Loaded(page) => type_counts(&page.list.cards)
                .into_iter()
                .map(|(kind, copies)| (kind.label(), copies))
                .collect(),
            _ => panic!("no deck loaded"),
        }
    }

    #[cfg(test)]
    pub fn search_box(&self) -> Entity<InputState> {
        self.search.clone()
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let user = self.user.clone();
        let id = self.deck_id.clone();
        let market = Preferences::current(cx).marketplace;
        self.load = Some(run(
            cx,
            move || (user.deck_page(&id, market), View::load(&user)),
            |this, (result, view), cx| {
                // Later it's what was picked here.
                if !matches!(this.state, State::Loaded(_)) {
                    this.view = view;
                }
                // What's saved is in what was loaded: saving starts another
                // load, and drops the one before. What's still being saved may
                // not be, nor get saved.
                if this.draft.as_ref().is_some_and(|d| d.saved) {
                    this.draft = None;
                }
                if this.moving_banner.as_ref().is_some_and(|m| m.saved) {
                    this.moving_banner = None;
                }
                if let Some(edit) = this.renaming.clone() {
                    if let Ok(None) = result {
                        edit.update(cx, |edit, cx| edit.close(cx));
                    } else if edit.read(cx).is_saved() {
                        this.renaming = None;
                    }
                }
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

    fn add(&mut self, slot: Slot, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        self.write(window, cx, move |user, deck| {
            user.add_to_deck(deck, &slot, delta).map(drop)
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
        let slot = card.slot();
        self.write(window, cx, move |user, deck| {
            user.move_card(deck, &slot, to, quantity)
        });
    }

    fn set_finish(
        &mut self,
        card: &DeckCard,
        finish: Finish,
        quantity: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let slot = card.slot();
        self.write(window, cx, move |user, deck| {
            user.set_finish(deck, &slot, finish, quantity)
        });
    }

    fn remove(&mut self, card: &DeckCard, window: &mut Window, cx: &mut Context<Self>) {
        let slot = card.slot();
        self.write(window, cx, move |user, deck| {
            user.set_deck_quantity(deck, &slot, 0)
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

    /// Edit the name in the header.
    pub(crate) fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Loaded(page) = &self.state else {
            return;
        };
        let (user, deck) = (self.user.clone(), &page.list.deck);
        let edit =
            cx.new(|cx| DeckNameEdit::new(user, &deck.id, &deck.name, TITLE_SIZE, window, cx));
        cx.subscribe(&edit, |this, edit, _: &DismissEvent, cx| {
            if this.renaming.as_ref() == Some(&edit) {
                this.renaming = None;
                cx.notify();
            }
        })
        .detach();
        self.renaming = Some(edit);
        cx.notify();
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
                    this.draft = None;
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

    fn export(
        &mut self,
        style: Style,
        finishes: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let user = self.user.clone();
        let id = self.deck_id.clone();
        run_in(
            window,
            cx,
            move || user.export_deck(&id, style, finishes),
            move |_, result, window, cx| match result {
                Ok(exported) => {
                    let what = match style {
                        Style::Arena => "the Arena list",
                        Style::Mtgo => "the MTGO list",
                        Style::Csv => "the CSV",
                    };
                    ui::copy_to_clipboard(exported.text, what, window, cx);
                    dialogs::notify_missing(&exported.missing, window, cx);
                }
                Err(e) => ui::notify_error(e, window, cx),
            },
        )
        .detach();
    }

    /// Save the deck as a CSV file.
    fn save_csv(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Loaded(page) = &self.state else {
            return;
        };
        let (user, id) = (self.user.clone(), self.deck_id.clone());
        dialogs::save_csv(
            &page.list.deck.name,
            move || user.export_deck(&id, Style::Csv, true),
            window,
            cx,
        );
    }

    fn open_card(&mut self, card_id: String, slot: Option<Slot>, cx: &mut Context<Self>) {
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
        let mut counts = Vec::new();
        if format.is_some() {
            counts.push(ui::format_name(format.as_deref()).to_string());
        }
        counts.push(ui::plural(main, "card", "cards"));
        if side > 0 {
            counts.push(format!("{side} sideboard"));
        }
        let maybe = list.count(Board::Maybe);
        if maybe > 0 {
            counts.push(format!("{maybe} maybe"));
        }
        let this = cx.entity().downgrade();
        let shiny = list.cards.iter().any(|c| c.finish != Finish::Nonfoil);
        let export = Button::new("deck-export")
            .ghost()
            .small()
            .icon(IconName::Copy)
            .tooltip("Export")
            .dropdown_menu(move |menu, _, _| {
                let item = |label: &'static str, style: Style, finishes: bool| {
                    let this = this.clone();
                    PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        let _ =
                            this.update(cx, |this, cx| this.export(style, finishes, window, cx));
                    })
                };
                menu.item(item("Copy as Arena list", Style::Arena, false))
                    // Arena doesn't take the marks; deck sites do.
                    .when(shiny, |menu| {
                        menu.item(item("Copy with foils marked", Style::Arena, true))
                    })
                    .item(item("Copy as MTGO list", Style::Mtgo, false))
                    .separator()
                    .item({
                        let this = this.clone();
                        PopupMenuItem::new("Save as CSV…").on_click(move |_, window, cx| {
                            let _ = this.update(cx, |this, cx| this.save_csv(window, cx));
                        })
                    })
            });
        let missing: u32 = missing_copies(list, &page.owned).map(|(_, n)| n).sum();
        let buy = (missing > 0).then(|| {
            Button::new("deck-buy")
                .ghost()
                .small()
                .child(
                    svg()
                        .data(include_bytes!("../../assets/icons/cart.svg").as_slice())
                        .size_4()
                        .flex_none()
                        .text_color(theme.foreground),
                )
                .tooltip(format!(
                    "Buy the {} you're missing",
                    ui::plural(missing, "card", "cards")
                ))
                .on_click(cx.listener(|this, _, window, cx| {
                    shopping_dialog::open(this.user.clone(), this.deck_id.clone(), window, cx)
                }))
        });
        let this = cx.entity().downgrade();
        let has_banner = page.banner.is_some();
        let more = Button::new("deck-more")
            .ghost()
            .small()
            .icon(IconName::Ellipsis)
            .dropdown_menu(move |menu, window, cx| {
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
                let (editor, format) = (this.clone(), format.clone());
                menu.item(item("Rename", Self::rename))
                    .submenu("Format", window, cx, move |menu, _, _| {
                        let editor = editor.clone();
                        ui::format_menu(
                            menu,
                            format.as_deref(),
                            "No format",
                            move |key, window, cx| {
                                let _ =
                                    editor.update(cx, |this, cx| this.set_format(key, window, cx));
                            },
                        )
                    })
                    .item(item("Change banner…", Self::choose_banner))
                    .when(has_banner, |menu| {
                        menu.item(item("Reposition banner", Self::move_banner))
                    })
                    .item(item("Duplicate…", Self::duplicate))
                    .item(item("Replace from text…", Self::replace_from_text))
                    .separator()
                    .item(item("Delete deck…", Self::delete))
            });

        h_flex()
            .when(page.banner.is_some(), |s| s.min_h(px(HEADER_HEIGHT)))
            .px_4()
            .pt_2()
            .pb_2()
            .gap_1()
            // Everything goes with the title, not with what's below it.
            .items_start()
            .child(
                h_flex()
                    .flex_none()
                    .h(px(TITLE_HEIGHT))
                    .child(back_button(cx)),
            )
            .child(
                v_flex()
                    .min_w_0()
                    .flex_1()
                    .child(
                        h_flex().h(px(TITLE_HEIGHT)).child(match &self.renaming {
                            Some(edit) => div()
                                .flex_1()
                                .min_w_0()
                                .max_w(px(RENAME_WIDTH))
                                // The frame sticks out.
                                .pr(px(6.))
                                .child(edit.clone())
                                .into_any_element(),
                            None => div()
                                .id("deck-title")
                                .text_size(TITLE_SIZE)
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate()
                                .cursor_pointer()
                                .tooltip(|window, cx| Tooltip::new("Rename").build(window, cx))
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.rename(window, cx)),
                                )
                                .child(list.deck.name.clone())
                                .test_support()
                                .into_any_element(),
                        }),
                    )
                    .child(
                        h_flex()
                            .text_xs()
                            .child(
                                Label::new(format!("{} ·\u{a0}", counts.join(" · ")))
                                    .text_color(theme.muted_foreground)
                                    .truncate(),
                            )
                            .child(price_label(page.price, side > 0, cx)),
                    )
                    .children(
                        self.render_types(page, cx)
                            .map(|types| div().pt_2().child(types)),
                    ),
            )
            .child(
                h_flex().flex_none().h(px(TITLE_HEIGHT)).child(
                    h_flex()
                        .gap_1()
                        .rounded(theme.radius)
                        // Readable on any art.
                        .bg(theme.background.opacity(0.6))
                        .children(buy)
                        .child(export)
                        .child(more),
                ),
            )
            .into_any_element()
    }

    /// How many cards of each type are in the deck, `None` without cards.
    fn render_types(&self, page: &DeckPage, cx: &App) -> Option<AnyElement> {
        let theme = cx.theme();
        let counts = type_counts(&page.list.cards);
        if counts.is_empty() {
            return None;
        }
        let counts = counts.into_iter().map(|(kind, copies)| {
            let label = kind.label();
            h_flex()
                .id(ElementId::Name(format!("type-{label}").into()))
                .gap(px(5.))
                .tooltip(move |window, cx| {
                    Tooltip::new(format!("{label}: {copies}")).build(window, cx)
                })
                .map(|s| match type_symbol(kind, 16., theme.muted_foreground) {
                    Some(symbol) => s.child(symbol),
                    None => s.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(label),
                    ),
                })
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(copies.to_string()),
                )
                .test_support()
        });
        let row = h_flex().flex_wrap().gap_x_4().gap_y_1().children(counts);
        Some(row.into_any_element())
    }

    /// What to show of the deck, and how.
    fn render_toolbar(&self, page: &DeckPage, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let pane = ui::segmented(
            "deck-pane",
            &Pane::ALL.map(Pane::label),
            (Pane::ALL.iter().position(|p| *p == self.pane)).unwrap_or(0),
            move |i, _, cx| {
                let _ = this.update(cx, |this, cx| this.set_pane(Pane::ALL[i], cx));
            },
            cx,
        );
        let actions = match self.pane {
            Pane::Cards => self.render_view_menus(cx),
            Pane::Tokens => Vec::new(),
            Pane::Primer => self.render_primer_actions(page, cx),
        };
        h_flex()
            .flex_none()
            .flex_wrap()
            .justify_between()
            .min_h(px(44.))
            .px_4()
            .py_2()
            .gap_x_3()
            .gap_y_2()
            .child(div().flex_none().child(pane))
            .child(h_flex().flex_none().gap_2().children(actions))
            .into_any_element()
    }

    /// How the cards are grouped, sorted and laid out.
    fn render_view_menus(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let view = self.view;
        let this = cx.entity().downgrade();
        // Changes the view to `to`.
        let item = move |label: &'static str, to: View| {
            let this = this.clone();
            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                let _ = this.update(cx, |this, cx| this.set_view(to, window, cx));
            })
        };
        let group_item = item.clone();
        let group = ui::dropdown("deck-group")
            .ghost()
            .label(format!("Group: {}", view.group.label()))
            .dropdown_menu(move |menu, _, _| {
                GroupBy::ALL.into_iter().fold(menu, |menu, group| {
                    let to = View { group, ..view };
                    menu.item(group_item(group.label(), to).checked(group == view.group))
                })
            });
        let sort = ui::dropdown("deck-sort")
            .ghost()
            .icon(match view.sort.descending {
                true => IconName::ArrowDown,
                false => IconName::ArrowUp,
            })
            .label(format!("Sort: {}", view.sort.by.label()))
            .dropdown_menu(move |menu, _, _| {
                let menu = SortBy::ALL.into_iter().fold(menu, |menu, by| {
                    let sorted = by == view.sort.by;
                    let sort = if sorted { view.sort } else { Sort::new(by) };
                    menu.item(item(by.label(), View { sort, ..view }).checked(sorted))
                });
                let reversed = Sort {
                    descending: !view.sort.descending,
                    ..view.sort
                };
                let to = View {
                    sort: reversed,
                    ..view
                };
                menu.separator().item(item("Reverse the order", to))
            });
        let this = cx.entity().downgrade();
        let layout = ui::segmented(
            "deck-layout",
            &Layout::ALL.map(Layout::label),
            (Layout::ALL.iter().position(|l| *l == view.layout)).unwrap_or(0),
            move |i, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    let layout = Layout::ALL[i];
                    this.set_view(
                        View {
                            layout,
                            ..this.view
                        },
                        window,
                        cx,
                    )
                });
            },
            cx,
        );
        vec![group.into_any_element(), sort.into_any_element(), layout]
    }
}

/// `content`, which scrolls, fading out at its top rather than being cut off:
/// no line sets it apart from what's above.
fn fading(content: AnyElement, cx: &App) -> AnyElement {
    let background = cx.theme().background;
    div()
        .relative()
        .flex()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .h_full()
        .child(content)
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(FADE_HEIGHT))
                .bg(linear_gradient(
                    180.,
                    linear_color_stop(background, 0.),
                    linear_color_stop(background.opacity(0.), 1.),
                )),
        )
        .into_any_element()
}

/// Says that there's nothing to show, and what to do about it.
fn empty(title: &'static str, hint: &'static str, cx: &App) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .items_center()
        .justify_center()
        .gap_2()
        .p_6()
        .child(Label::new(title).font_weight(FontWeight::SEMIBOLD))
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .text_center()
                .child(hint),
        )
}

fn type_symbol(kind: TypeGroup, size: f32, color: Hsla) -> Option<Svg> {
    let symbol = svg().data(ui::type_symbol(kind)?);
    Some(symbol.size(px(size)).flex_none().text_color(color))
}

fn is_commander_format(format: Option<&str>) -> bool {
    format
        .and_then(mooligan_core::legality::rules)
        .is_some_and(|r| r.commander.is_some())
}

/// The deck's price on the marketplace picked in the settings, with more about it in a tooltip.
fn price_label(price: DeckPrice, sideboard: bool, cx: &App) -> impl IntoElement + use<> {
    let muted = cx.theme().muted_foreground;
    h_flex()
        .id("deck-price")
        .flex_none()
        .gap_1()
        .child(Label::new(ui::price(price.total, cx)).text_color(muted))
        .child(Icon::new(IconName::Info).size_3().text_color(muted))
        .tooltip(move |window, cx| {
            Tooltip::element(move |_, cx| price_details(price, sideboard, cx))
                .p_3()
                .build(window, cx)
        })
        .test_support()
}

fn price_details(price: DeckPrice, sideboard: bool, cx: &App) -> impl IntoElement + use<> {
    let muted = cx.theme().muted_foreground;
    let row = |label: &'static str, amount: f64| {
        h_flex()
            .id(label)
            .justify_between()
            .gap_6()
            .child(Label::new(label).text_color(muted))
            .child(Label::new(ui::price(amount, cx)))
    };
    v_flex()
        .gap_1()
        .child(row("Total", price.total).font_weight(FontWeight::SEMIBOLD))
        .when(sideboard, |s| s.child(row("Sideboard", price.sideboard)))
        .child(row("Without basic lands", price.without_basics))
        .child(row("Cheapest printings", price.cheapest))
        .child(row("Cards you don't own", price.missing))
        .when(price.unpriced > 0, |s| {
            let cards = ui::plural(price.unpriced, "card has", "cards have");
            s.child(
                Label::new(format!("{cards} no known price"))
                    .pt_1()
                    .text_xs()
                    .text_color(muted),
            )
        })
}

/// Copies of each type among the cards the deck is played with: the main
/// deck's and the commander's, as in the header's count.
fn type_counts(cards: &[DeckCard]) -> BTreeMap<TypeGroup, u32> {
    let mut counts = BTreeMap::new();
    for card in cards {
        if matches!(card.board, Board::Main | Board::Commander) {
            *counts.entry(TypeGroup::of_card(card)).or_default() += card.quantity;
        }
    }
    counts
}

impl Render for DeckEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = match &self.state {
            State::Loaded(page) => page.clone(),
            State::Loading => return status("Loading deck…", cx),
            State::Deleted => return status("This deck was deleted.", cx),
            State::Failed(e) => return status(format!("Couldn't load this deck: {e}"), cx),
        };
        v_flex()
            .size_full()
            .child(
                v_flex()
                    .relative()
                    .flex_none()
                    .children(self.render_banner(&page, cx))
                    .child(self.render_header(&page, cx))
                    .children(self.render_reposition(&page, cx)),
            )
            .child(self.render_toolbar(&page, cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(match self.pane {
                        Pane::Cards => self.render_cards(&page, cx),
                        Pane::Tokens => fading(self.render_tokens(&page, cx), cx),
                        Pane::Primer => fading(self.render_primer(&page, cx), cx),
                    })
                    .child(self.render_sidebar(&page, window, cx)),
            )
            .into_any_element()
    }
}

fn back_button(cx: &Context<DeckEditor>) -> Button {
    ui::back_button("deck-back", "Back to decks")
        .on_click(cx.listener(|_, _, _, cx| cx.emit(EditorEvent::Back)))
}

fn status(text: impl Into<SharedString>, cx: &mut Context<DeckEditor>) -> AnyElement {
    v_flex()
        .size_full()
        .p_4()
        .gap_3()
        .child(back_button(cx))
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(text.into()),
        )
        .into_any_element()
}

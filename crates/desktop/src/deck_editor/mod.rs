//! One deck: its cards in one of several views ([`cards`]), the tokens they
//! need ([`tokens`]), its combos ([`combos`]) and its primer ([`primer`]), under a [`banner`] and beside
//! its mana curve, legality issues, [`bracket`] and a search box to add cards
//! ([`sidebar`]). The cards can have [`categories`].
//! With an account, it can be made public, for others to like and comment on
//! ([`social`], [`comments`]).

mod banner;
mod bracket;
mod cards;
mod categories;
mod combos;
mod comments;
mod primer;
mod sidebar;
mod social;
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
use scrollrack_core::bracket::Estimate;
use scrollrack_core::decklist::Style;
use scrollrack_core::decks::arrange::{GroupBy, Sort, SortBy, TypeGroup};
use scrollrack_core::decks::price::DeckPrice;
use scrollrack_core::decks::shopping::{Missing, missing_copies};
use scrollrack_core::decks::{Deck, DeckCard, Slot};
use scrollrack_core::model::{Board, CardSummary, Finish, Marketplace};
use scrollrack_core::sync::protocol::PublicDeck;

use self::banner::Reposition;
use self::cards::{Layout, View};
use self::combos::ComboPane;
use self::comments::Comments;
use self::primer::Draft;
use self::social::Standing;
use crate::card_detail::Listed;
use crate::catalog::{Catalog, SearchError};
use crate::combos::Combos;
use crate::deck_name::DeckNameEdit;
use crate::deck_stats;
use crate::dialogs::{self, ImportTarget};
use crate::friends::Friends;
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
const TITLE_SIZE: Rems = rems(1.5);
/// Of the line the title is on, with the buttons beside it.
const TITLE_HEIGHT: f32 = 40.;
/// Of the header with a banner, which fills it.
const HEADER_HEIGHT: f32 = 136.;
/// The widest its box gets while it's being changed.
const RENAME_WIDTH: f32 = 480.;

/// What's shown of a deck.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pane {
    Cards,
    Tokens,
    /// If there's somewhere to get them from.
    Combos,
    Primer,
    /// Of a public deck.
    Comments,
}

impl Pane {
    const ALL: [Pane; 5] = [
        Pane::Cards,
        Pane::Tokens,
        Pane::Combos,
        Pane::Primer,
        Pane::Comments,
    ];

    fn label(self) -> &'static str {
        match self {
            Pane::Cards => "Cards",
            Pane::Tokens => "Tokens",
            Pane::Combos => "Combos",
            Pane::Primer => "Primer",
            Pane::Comments => "Comments",
        }
    }
}

/// Work on the user's data with an argument, run in the background.
pub type Shared<A, T> = Arc<dyn Fn(&UserData, A) -> Result<T, String> + Send + Sync>;

/// A deck that isn't the user's: shown like theirs, but there's no changing it,
/// only making it one of theirs.
#[derive(Clone)]
pub struct Preview {
    /// Its page, with the prices of a marketplace.
    pub load: Shared<Marketplace, DeckPage>,
    /// The copies to buy to build it.
    pub missing: Shared<Marketplace, Vec<Missing>>,
    /// Make it one of the user's decks.
    pub save: Shared<(), Deck>,
    pub origin: Origin,
}

/// Where a deck that isn't the user's is from.
#[derive(Clone)]
pub enum Origin {
    /// A deck site.
    Site {
        name: &'static str,
        /// The deck, there.
        url: String,
        /// What else there is to know of it, a line each.
        about: Vec<SharedString>,
    },
    /// Someone who made it public.
    Person(Arc<PublicDeck>),
}

pub enum EditorEvent {
    Back,
    /// Open the user's deck with this id: the preview was made one.
    Open(String),
    /// Show a card.
    OpenCard(Listed),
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
    friends: Entity<Friends>,
    catalog: Catalog,
    deck_id: String,
    /// Instead of the user's deck with that id.
    preview: Option<Arc<Preview>>,
    /// While the preview is being made one of the user's decks.
    saving: bool,
    /// Of someone's public deck.
    standing: Option<Standing>,
    /// Since they were first looked at.
    comments: Option<Entity<Comments>>,
    state: State,
    /// Of the deck as it was loaded.
    bracket: Result<Option<Estimate>, String>,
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
    combos: ComboPane,
    combos_task: Option<Task<()>>,
    view: View,
    /// The primer, while it's being written.
    draft: Option<Draft>,
    /// The name, while it's being changed.
    renaming: Option<Entity<DeckNameEdit>>,
    /// The banner, while it's being moved.
    moving_banner: Option<Reposition>,
    /// The card under the pointer, shown next to it, and which of the places
    /// it's shown in: see [`cards`].
    hovered: Option<(Slot, usize)>,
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
        friends: Entity<Friends>,
        catalog: Catalog,
        deck_id: String,
        decoded: Entity<LruImageCache>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with((user, friends), catalog, deck_id, None, decoded, window, cx)
    }

    /// A deck that isn't the user's.
    pub fn preview(
        user: UserData,
        friends: Entity<Friends>,
        catalog: Catalog,
        preview: Preview,
        decoded: Entity<LruImageCache>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (data, preview) = ((user, friends), Some(Arc::new(preview)));
        Self::with(data, catalog, String::new(), preview, decoded, window, cx)
    }

    fn with(
        (user, friends): (UserData, Entity<Friends>),
        catalog: Catalog,
        deck_id: String,
        preview: Option<Arc<Preview>>,
        decoded: Entity<LruImageCache>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let images = ImageStore::global(cx);
        let search =
            crate::query_box::state("Add cards: name or search, e.g. t:goblin c:r", window, cx);
        let mut subscriptions = vec![
            cx.subscribe_in(&search, window, Self::on_search_event),
            cx.observe(&images, |_, _, cx| cx.notify()),
            cx.observe(&friends, |_, _, cx| cx.notify()),
            cx.observe(&Revision::global(cx), |this: &mut Self, revision, cx| {
                let current = *revision.read(cx);
                if current != this.revision {
                    this.revision = current;
                    this.reload(cx);
                }
            }),
            preferences::on_marketplace(cx, |this: &mut Self, cx| this.reload(cx)),
            Revision::on_catalog(cx, |this: &mut Self, cx| {
                if matches!(this.results, Results::Cards(..)) {
                    this.run_search(cx);
                }
            }),
            cx.on_release(|this, cx| {
                this.decoded.update(cx, |decoded, _| decoded.reserve(0));
                this.keep_draft(cx);
            }),
            cx.on_app_quit(|this, cx| {
                this.keep_draft(cx);
                async {}
            }),
        ];
        if let Some(combos) = Combos::global(cx) {
            subscriptions.push(cx.observe(&combos, |this: &mut Self, combos, cx| {
                let version = combos.read(cx).version;
                this.combos_changed(version, cx)
            }));
        }
        let mut this = Self {
            user,
            friends,
            catalog,
            deck_id,
            preview,
            saving: false,
            standing: None,
            comments: None,
            state: State::Loading,
            bracket: Ok(None),
            revision: Revision::current(cx),
            load: None,
            search,
            results: Results::Idle,
            debounce: None,
            search_task: None,
            add_board: Board::Main,
            selected: None,
            pane: Pane::Cards,
            combos: ComboPane::default(),
            combos_task: None,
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
        this.standing = this.someones().map(|deck| Standing::of(deck));
        this.reload(cx);
        this
    }

    pub fn deck_id(&self) -> &str {
        &self.deck_id
    }

    /// Whether it's the user's deck, to be changed.
    fn editable(&self) -> bool {
        self.preview.is_none()
    }

    /// The cards listed along with one that was opened, in order. `slot` says
    /// whether it was opened as one of the deck's.
    pub fn listed(&self, card_id: &str, slot: bool, cx: &App) -> Vec<Listed> {
        let State::Loaded(page) = &self.state else {
            return Vec::new();
        };
        let has = |ids: &[String]| ids.iter().any(|id| id == card_id);
        if !slot {
            let found: Vec<String> = match &self.results {
                Results::Cards(cards, _) => cards.iter().map(|c| c.id.clone()).collect(),
                _ => Vec::new(),
            };
            let tokens = match self.pane {
                Pane::Tokens => tokens::shown(page).map(|t| t.card.id.clone()).collect(),
                _ => Vec::new(),
            };
            if let Some(ids) = [found, tokens].into_iter().find(|ids| has(ids)) {
                return ids.into_iter().map(Listed::new).collect();
            }
            // Those of a preview have no slots.
            if self.editable() {
                return Vec::new();
            }
        }
        self.arranged(page, cx)
            .map(|card| self.as_listed(card.slot()))
            .collect()
    }

    /// A card of the deck. Its slot is for changing it, so a deck that can't
    /// be has none.
    fn as_listed(&self, slot: Slot) -> Listed {
        let mut card = Listed::of_slot(slot);
        card.slot = card.slot.filter(|_| self.editable());
        card
    }

    /// The finish the deck has a printing in, if it has it. Or has one that
    /// left the catalog, which this one is shown for.
    fn finish_of(&self, card_id: &str) -> Option<Finish> {
        let State::Loaded(page) = &self.state else {
            return None;
        };
        let cards = &page.list.cards;
        let shown = |c: &&DeckCard| c.card.as_ref().is_some_and(|c| c.id == card_id);
        (cards.iter().find(|c| c.card_id == card_id))
            .or_else(|| cards.iter().find(shown))
            .map(|c| c.finish)
    }

    pub fn set_selected(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.selected = id;
        // An opened card covers the one the pointer is on.
        self.hovered = None;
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

    fn set_pane(&mut self, pane: Pane, window: &mut Window, cx: &mut Context<Self>) {
        if pane == Pane::Comments {
            self.open_comments(window, cx);
        }
        self.pane = pane;
        self.hovered = None;
        self.decoded.update(cx, |decoded, _| decoded.reserve(0));
        if pane == Pane::Combos {
            self.load_combos(cx);
        }
        cx.notify();
    }

    fn set_hovered(&mut self, place: Option<(Slot, usize)>, cx: &mut Context<Self>) {
        if self.hovered != place {
            self.hovered = place;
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
        let preview = self.preview.clone();
        let market = Preferences::current(cx).marketplace;
        // Those of two cards count for the bracket.
        let combos = Combos::global(cx).map(|combos| {
            let combos = combos.read(cx);
            self.combos.version = combos.version;
            combos.store.clone()
        });
        self.load = Some(run(
            cx,
            move || {
                let page = match &preview {
                    Some(preview) => (preview.load)(&user, market).map(Some),
                    None => user.deck_page(&id, market),
                };
                let bracket = match &page {
                    Ok(Some(page)) => user.bracket(combos.as_deref(), &page.list),
                    _ => Ok(None),
                };
                (page, bracket, View::load(&user))
            },
            |this, (result, bracket, view), cx| {
                this.bracket = bracket;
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
                if this.pane == Pane::Combos {
                    this.load_combos(cx);
                }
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

    /// Swap every card for its cheapest printing, after asking: there's no
    /// way back to the printings that were picked.
    pub(crate) fn use_cheapest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Loaded(page) = &self.state else {
            return;
        };
        let market = Preferences::current(cx).marketplace;
        let price = page.price;
        let cost = ui::price(price.cheapest, cx);
        // The total leaves out cards that may have a price in another printing.
        let cost = if price.unpriced == 0 {
            format!("{cost} instead of {}", ui::price(price.total, cx))
        } else {
            cost
        };
        let this = cx.entity().downgrade();
        dialogs::propose(
            "Use the cheapest printings?",
            format!(
                "Every card changes to its cheapest printing on {}, foil or not. The deck \
                 will cost {cost}. The printings it has now aren't remembered.",
                market.name()
            ),
            "Change printings",
            window,
            cx,
            move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    let (user, id) = (this.user.clone(), this.deck_id.clone());
                    write_in(
                        window,
                        cx,
                        Revision::decks_changed,
                        move || user.use_cheapest_printings(&id, market),
                        |_, result, window, cx| match result {
                            Ok(0) => ui::notify_success("No printings changed", window, cx),
                            Ok(n) => ui::notify_success(
                                format!(
                                    "Changed the printing of {}",
                                    ui::plural(n, "card", "cards")
                                ),
                                window,
                                cx,
                            ),
                            Err(e) => ui::notify_error(e, window, cx),
                        },
                    );
                });
            },
        );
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
                        Style::Archidekt => "the list for Archidekt",
                        Style::Moxfield => "the list for Moxfield",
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

    /// Make the preview one of the user's decks, and open that.
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preview) = self.preview.clone().filter(|_| !self.saving) else {
            return;
        };
        let user = self.user.clone();
        self.saving = true;
        cx.notify();
        run_in(
            window,
            cx,
            move || (preview.save)(&user, ()),
            |this, result, window, cx| {
                this.saving = false;
                cx.notify();
                match result {
                    Ok(deck) => {
                        Revision::decks_changed(cx);
                        cx.emit(EditorEvent::Open(deck.id));
                    }
                    Err(e) => ui::notify_error(e, window, cx),
                }
            },
        )
        .detach();
    }

    fn open_missing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let user = self.user.clone();
        match self.preview.clone() {
            Some(preview) => {
                let market = Preferences::current(cx).marketplace;
                let load = move || (preview.missing)(&user, market);
                shopping_dialog::open_with(load, window, cx);
            }
            None => shopping_dialog::open(user, self.deck_id.clone(), window, cx),
        }
    }

    fn open_card(&mut self, card: Listed, cx: &mut Context<Self>) {
        self.selected = Some(card.card_id.clone());
        cx.emit(EditorEvent::OpenCard(card));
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
        if let Some(deck) = self.someones() {
            counts.push(format!("By {}", deck.owner.username));
        }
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
        let categorized = !page.categories.deck.is_empty();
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
                    .when(categorized, |menu| {
                        menu.item(item(
                            "Copy for Archidekt, with categories",
                            Style::Archidekt,
                            true,
                        ))
                        .item(item(
                            "Copy for Moxfield, with tags",
                            Style::Moxfield,
                            true,
                        ))
                    })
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
                .on_click(cx.listener(|this, _, window, cx| this.open_missing(window, cx)))
        });
        let stats = self.stats(&list.deck, cx).map(|stats| {
            Label::new(format!("\u{a0}· {}", deck_stats::text(stats)))
                .text_color(theme.muted_foreground)
                .flex_none()
        });
        let visibility = self.render_visibility(&list.deck, cx);
        let theme = cx.theme();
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
                    .item(item("Use cheapest printings…", Self::use_cheapest))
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
                                .when(self.editable(), |title| {
                                    title
                                        .cursor_pointer()
                                        .tooltip(|window, cx| {
                                            Tooltip::new("Rename").build(window, cx)
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.rename(window, cx)
                                        }))
                                })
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
                            .child(price_label(page.price, side > 0, cx))
                            .children(stats),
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
                        .map(|actions| match &self.preview {
                            Some(preview) => {
                                actions.children(self.render_preview_actions(preview, cx))
                            }
                            None => actions.children(visibility).child(export).child(more),
                        }),
                ),
            )
            .into_any_element()
    }

    /// For a deck that isn't the user's: making it theirs, and seeing it
    /// where it is, or liking it.
    fn render_preview_actions(&self, preview: &Preview, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let first = match &preview.origin {
            Origin::Site { name, url, .. } => {
                let url = url.clone();
                let open = Button::new("deck-site")
                    .ghost()
                    .small()
                    .icon(IconName::ExternalLink)
                    .tooltip(format!("Open on {name}"))
                    .on_click(move |_, _, cx| cx.open_url(&url));
                Some(open.into_any_element())
            }
            Origin::Person(_) => self.render_like(cx),
        };
        let save = Button::new("deck-save")
            .primary()
            .small()
            .icon(IconName::Plus)
            .label("Add to my decks")
            .loading(self.saving)
            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx)));
        first.into_iter().chain([save.into_any_element()]).collect()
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
        let shown = self.shown_pane(cx);
        let has_combos = Combos::global(cx).is_some();
        let panes: Vec<Pane> = (self.panes(cx).iter().copied())
            .filter(|p| *p != Pane::Combos || has_combos)
            .collect();
        let labels: Vec<&'static str> = panes.iter().map(|p| p.label()).collect();
        let pane = ui::segmented(
            "deck-pane",
            &labels,
            (panes.iter().position(|p| *p == shown)).unwrap_or(0),
            move |i, window, cx| {
                let _ = this.update(cx, |this, cx| this.set_pane(panes[i], window, cx));
            },
            cx,
        );
        let actions = match shown {
            Pane::Cards => self.render_view_menus(page, cx),
            Pane::Tokens | Pane::Combos => Vec::new(),
            Pane::Primer if self.editable() => self.render_primer_actions(page, cx),
            Pane::Primer | Pane::Comments => Vec::new(),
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
    fn render_view_menus(&self, page: &DeckPage, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let view = self.view;
        let grouped = self.group(page);
        let by_category = self.has_categories(page);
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
            .label(format!("Group: {}", grouped.label()))
            .dropdown_menu(move |menu, _, _| {
                (GroupBy::ALL.into_iter())
                    .filter(|group| *group != GroupBy::Category || by_category)
                    .fold(menu, |menu, group| {
                        let to = View { group, ..view };
                        menu.item(group_item(group.label(), to).checked(group == grouped))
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
        .and_then(scrollrack_core::legality::rules)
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
    let row = |label, amount| ui::price_row(label, amount, cx);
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
                    .child(match self.shown_pane(cx) {
                        Pane::Cards => self.render_cards(&page, cx),
                        Pane::Tokens => fading(self.render_tokens(&page, cx), cx),
                        Pane::Combos => fading(self.render_combos(cx), cx),
                        Pane::Primer => fading(self.render_primer(&page, cx), cx),
                        Pane::Comments => {
                            let comments = div().size_full().children(self.comments.clone());
                            fading(comments.into_any_element(), cx)
                        }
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

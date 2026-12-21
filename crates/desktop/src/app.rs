//! The main window's root view and router: a custom title bar with the
//! Search / Decks / Collection / Friends / Sets switcher (and the search box on the Search
//! tab), the current tab's view below, and the card detail panel on the
//! right when a card is open (on any tab).

use gpui_kit::component::{ActiveTheme as _, Theme, TitleBar, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Styled as _, Subscription, TitlebarOptions, Window,
    WindowOptions, div, point, px,
};
use mooligan_core::sets::CardSet;

use crate::account_dialog;
use crate::card_detail::{CardDetailView, DeckSlot, DetailEvent, PANEL_WIDTH};
use crate::card_grid::{CardGrid, GridEvent};
use crate::catalog::{Catalog, OpenError};
use crate::collection_view::{CollectionEvent, CollectionView, Source};
use crate::deck_editor::{DeckEditor, EditorEvent};
use crate::decks_view::{DecksEvent, DecksView};
use crate::filter_bar::FilterBar;
use crate::friends::Friends;
use crate::friends_view::{FriendsEvent, FriendsView};
use crate::image_cache::LruImageCache;
use crate::search_view::{SearchEvent, SearchView};
use crate::set_page::{SetPage, SetPageEvent};
use crate::sets_view::{SetsEvent, SetsView};
use crate::sync::{self, AccountSync};
use crate::ui;
use crate::user_data::UserData;

/// Decoded images kept in memory: a screenful of grid rows plus the detail
/// panel, with room to scroll back without re-decoding.
const DECODED_IMAGES: usize = 160;

/// Height of the title bar, which doubles as the search toolbar.
const TITLE_BAR_HEIGHT: f32 = 44.;
/// Width of the title bar's side slots (the tab switcher, and the search
/// summary and account button). Equal widths keep the search box centered in the window.
/// The switcher's five tabs must fit (checked by a test).
pub(crate) const TITLE_BAR_SIDE: f32 = 330.;
/// Padding on either side of each tab's label in the switcher.
const TAB_PADDING: f32 = 8.;
/// macOS traffic light buttons are this tall; they're centered in the bar.
const TRAFFIC_LIGHT_SIZE: f32 = 14.;

/// Window options for a window whose root view draws [`title_bar`] instead of
/// the system's title bar.
pub fn window_options() -> WindowOptions {
    let inset = (TITLE_BAR_HEIGHT - TRAFFIC_LIGHT_SIZE) / 2.;
    let base = TitleBar::window_options();
    WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some("Mooligan".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(inset), px(inset))),
        }),
        ..base
    }
}

/// The window's title bar: `start` (the tab switcher, or the app name),
/// `center` (the search box), and `end` (the search summary and the account
/// button). It drags the window, zooms it on double click, and draws the window buttons on Windows
/// and Linux.
fn title_bar(
    start: Option<AnyElement>,
    center: Option<AnyElement>,
    end: impl IntoIterator<Item = AnyElement>,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    let side = px(TITLE_BAR_SIDE);
    let bar = TitleBar::new().h(px(TITLE_BAR_HEIGHT));
    // Clear the traffic lights, which sit further in than in a stock bar.
    #[cfg(target_os = "macos")]
    let bar = bar.pl(px(TITLE_BAR_HEIGHT - TRAFFIC_LIGHT_SIZE + 60.));
    bar.bg(theme.background)
        .border_color(theme.border)
        .child(
            h_flex()
                .w(side)
                .flex_shrink_0()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(start.unwrap_or_else(|| "Mooligan".into_any_element())),
        )
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .justify_center()
                .children(center.map(|c| div().w_full().max_w(px(640.)).child(c))),
        )
        .child(
            h_flex()
                .w(side)
                .flex_shrink_0()
                .justify_end()
                .gap_2()
                .pr_3()
                .children(end),
        )
}

/// What to show at launch (from the command line).
#[derive(Default)]
pub struct Startup {
    pub query: Option<String>,
    pub card: Option<String>,
    pub tab: Option<Tab>,
    pub deck: Option<String>,
    /// A deck list to import through the import dialog (dev flag).
    pub import_deck: Option<String>,
}

/// The top-level sections, in switcher order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Search,
    Decks,
    Collection,
    Friends,
    Sets,
}

impl Tab {
    const ALL: [Tab; 5] = [
        Tab::Search,
        Tab::Decks,
        Tab::Collection,
        Tab::Friends,
        Tab::Sets,
    ];
    const LABELS: [&'static str; 5] = ["Search", "Decks", "Collection", "Friends", "Sets"];
}

pub struct MooliganApp {
    content: Content,
    _subscriptions: Vec<Subscription>,
}

enum Content {
    Ready(Box<Ready>),
    NoCatalog(OpenError),
}

/// The Decks and Collection tabs, when the user database opened.
struct UserViews {
    user: UserData,
    decks: Entity<DecksView>,
    collection: Entity<CollectionView>,
    editor: Option<Entity<DeckEditor>>,
    account: Entity<AccountSync>,
    friends: Entity<Friends>,
    friends_view: Entity<FriendsView>,
}

struct Ready {
    catalog: Catalog,
    decoded: Entity<LruImageCache>,
    tab: Tab,
    search: Entity<SearchView>,
    filters: Entity<FilterBar>,
    grid: Entity<CardGrid>,
    sets: Entity<SetsView>,
    set_page: Option<Entity<SetPage>>,
    user: Result<UserViews, String>,
    detail: Option<Entity<CardDetailView>>,
}

impl MooliganApp {
    pub fn new(
        catalog: Result<Catalog, OpenError>,
        user: Option<Result<(UserData, sync::Config), String>>,
        startup: Startup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Follow the system's light/dark appearance, now and when it changes.
        Theme::sync_system_appearance(Some(window), cx);
        let mut subscriptions = vec![cx.observe_window_appearance(window, |_, window, cx| {
            Theme::sync_system_appearance(Some(window), cx);
        })];

        let content = match catalog {
            Ok(catalog) => {
                let decoded = cx.new(|cx| LruImageCache::new(DECODED_IMAGES, cx));
                let search = cx.new(|cx| SearchView::new(catalog.clone(), window, cx));
                let filters =
                    cx.new(|cx| FilterBar::new(search.clone(), catalog.clone(), window, cx));
                let grid = cx.new(|cx| CardGrid::new(decoded.clone(), cx));
                // The title bar shows the search box and its status.
                subscriptions.push(cx.observe(&search, |_, _, cx| cx.notify()));
                subscriptions.push(cx.subscribe(&search, |this, _, event, cx| match event {
                    SearchEvent::Results(cards) => {
                        if let Some(ready) = this.ready() {
                            ready
                                .grid
                                .update(cx, |grid, cx| grid.set_cards(cards.clone(), cx));
                        }
                    }
                }));
                subscriptions.push(cx.subscribe(&grid, |this, _, event, cx| match event {
                    GridEvent::Open(card) => this.open_card(&card.id, None, cx),
                }));
                let sets = cx.new(|cx| SetsView::new(catalog.clone(), window, cx));
                subscriptions.push(
                    cx.subscribe_in(&sets, window, |this, _, event, window, cx| match event {
                        SetsEvent::Open(set) => this.open_set(set.clone(), window, cx),
                    }),
                );
                let user = match user {
                    Some(Ok((user, account))) => Ok(Self::user_views(
                        user,
                        account,
                        &decoded,
                        &mut subscriptions,
                        window,
                        cx,
                    )),
                    Some(Err(e)) => Err(e),
                    None => Err("no user database".to_string()),
                };
                Content::Ready(Box::new(Ready {
                    catalog,
                    decoded,
                    tab: Tab::Search,
                    search,
                    filters,
                    grid,
                    sets,
                    set_page: None,
                    user,
                    detail: None,
                }))
            }
            Err(e) => Content::NoCatalog(e),
        };

        let mut this = Self {
            content,
            _subscriptions: subscriptions,
        };
        if let Some(ready) = this.ready()
            && let Some(query) = &startup.query
        {
            let search = ready.search.clone();
            search.update(cx, |search, cx| search.set_query(query, window, cx));
        }
        if let Some(tab) = startup.tab {
            this.set_tab(tab, window, cx);
        }
        if let Some(deck) = startup.deck {
            this.open_deck(deck, window, cx);
        }
        if let Some(id) = &startup.card {
            this.open_card(id, None, cx);
        }
        if let Some(text) = startup.import_deck {
            // The dialog layer exists once the window's root is built.
            cx.spawn_in(window, async move |this, cx| {
                let _ = this.update_in(cx, |this, window, cx| this.import_deck(text, window, cx));
            })
            .detach();
        }
        this
    }

    fn import_deck(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tab(Tab::Decks, window, cx);
        let Some(ready) = self.ready() else { return };
        let Ok(views) = &ready.user else { return };
        let form = views
            .decks
            .clone()
            .update(cx, |decks, cx| decks.open_import(window, cx));
        form.update(cx, |form, cx| form.run_text(text, window, cx));
    }

    fn user_views(
        user: UserData,
        account: sync::Config,
        decoded: &Entity<LruImageCache>,
        subscriptions: &mut Vec<Subscription>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> UserViews {
        let decks = cx.new(|cx| DecksView::new(user.clone(), decoded.clone(), cx));
        let collection = cx
            .new(|cx| CollectionView::new(user.clone(), Source::Own, decoded.clone(), window, cx));
        subscriptions.push(cx.subscribe_in(
            &decks,
            window,
            |this, _, event, window, cx| match event {
                DecksEvent::Open(id) => this.open_deck(id.clone(), window, cx),
            },
        ));
        subscriptions.push(cx.subscribe(&collection, |this, _, event, cx| match event {
            CollectionEvent::OpenCard(id) => this.open_card(id, None, cx),
        }));
        let account = cx.new(|cx| AccountSync::new(user.clone(), account, cx));
        subscriptions.push(cx.observe(&account, |_, _, cx| cx.notify()));
        subscriptions.push(cx.observe_window_activation(window, {
            let account = account.clone();
            move |_, window, cx| {
                if window.is_window_active() {
                    account.update(cx, |account, cx| account.focused(cx));
                }
            }
        }));
        let friends = cx.new(|cx| Friends::new(account.clone(), user.clone(), cx));
        let friends_view = cx
            .new(|cx| FriendsView::new(friends.clone(), user.clone(), decoded.clone(), window, cx));
        subscriptions.push(
            cx.subscribe(&friends_view, |this, _, event, cx| match event {
                FriendsEvent::OpenCard(id) => this.open_card(id, None, cx),
            }),
        );
        UserViews {
            user,
            decks,
            collection,
            editor: None,
            account,
            friends,
            friends_view,
        }
    }

    fn ready(&mut self) -> Option<&mut Ready> {
        match &mut self.content {
            Content::Ready(ready) => Some(ready),
            Content::NoCatalog(_) => None,
        }
    }

    #[cfg(test)]
    pub fn account(&self) -> Entity<AccountSync> {
        self.user_views_for_test().account.clone()
    }

    #[cfg(test)]
    pub fn decks(&self) -> Entity<DecksView> {
        self.user_views_for_test().decks.clone()
    }

    #[cfg(test)]
    pub fn friends_view(&self) -> Entity<FriendsView> {
        self.user_views_for_test().friends_view.clone()
    }

    #[cfg(test)]
    pub fn editor(&self) -> Option<Entity<DeckEditor>> {
        self.user_views_for_test().editor.clone()
    }

    #[cfg(test)]
    pub fn detail(&self) -> Option<Entity<CardDetailView>> {
        match &self.content {
            Content::Ready(ready) => ready.detail.clone(),
            Content::NoCatalog(_) => None,
        }
    }

    #[cfg(test)]
    fn user_views_for_test(&self) -> &UserViews {
        match &self.content {
            Content::Ready(ready) => ready.user.as_ref().unwrap(),
            Content::NoCatalog(_) => panic!("no catalog"),
        }
    }

    fn set_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ready) = self.ready() else { return };
        if ready.tab == tab {
            // Clicking Decks again goes back to the deck list.
            if tab == Tab::Decks
                && let Ok(user) = &mut ready.user
            {
                user.editor = None;
            }
            // Likewise for Sets.
            if tab == Tab::Sets {
                ready.set_page = None;
            }
        }
        ready.tab = tab;
        if tab == Tab::Search {
            let search = ready.search.clone();
            search.update(cx, |search, cx| search.focus(window, cx));
        }
        if tab == Tab::Friends
            && let Ok(views) = &ready.user
        {
            let view = views.friends_view.clone();
            view.update(cx, |view, cx| view.show(window, cx));
        }
        if tab == Tab::Sets {
            let sets = ready.sets.clone();
            match ready.set_page.clone() {
                Some(page) => page.update(cx, |page, cx| page.focus(window, cx)),
                None => sets.update(cx, |sets, cx| sets.show(window, cx)),
            }
        }
        cx.notify();
    }

    fn open_set(&mut self, set: CardSet, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ready) = self.ready() else { return };
        let (catalog, decoded) = (ready.catalog.clone(), ready.decoded.clone());
        let page = cx.new(|cx| SetPage::new(catalog, set, decoded, cx));
        cx.subscribe_in(&page, window, |this, page, event, window, cx| match event {
            SetPageEvent::Back => this.close_set(page, window, cx),
            SetPageEvent::OpenCard(id) => this.open_card(id, None, cx),
        })
        .detach();
        page.update(cx, |page, cx| page.focus(window, cx));
        ready.set_page = Some(page);
        cx.notify();
    }

    fn close_set(&mut self, page: &Entity<SetPage>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ready) = self.ready()
            && ready.set_page.as_ref() == Some(page)
        {
            ready.set_page = None;
            ready.detail = None;
            let sets = ready.sets.clone();
            sets.update(cx, |sets, cx| sets.show(window, cx));
            self.select(None, cx);
            cx.notify();
        }
    }

    pub(crate) fn open_deck(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ready) = self.ready() else { return };
        let catalog = ready.catalog.clone();
        let Ok(views) = &mut ready.user else { return };
        let user = views.user.clone();
        let editor = cx.new(|cx| DeckEditor::new(user, catalog, id, window, cx));
        cx.subscribe(&editor, |this, editor, event, cx| match event {
            EditorEvent::Back => this.close_deck(&editor, cx),
            EditorEvent::OpenCard { card_id, slot } => {
                let deck_id = editor.read(cx).deck_id().to_string();
                let slot = slot.clone().map(|(card_id, board)| DeckSlot {
                    deck_id,
                    board,
                    card_id,
                });
                this.open_card(card_id, slot, cx);
            }
        })
        .detach();
        views.editor = Some(editor);
        ready.tab = Tab::Decks;
        cx.notify();
    }

    fn close_deck(&mut self, editor: &Entity<DeckEditor>, cx: &mut Context<Self>) {
        if let Some(ready) = self.ready()
            && let Ok(views) = &mut ready.user
            && views.editor.as_ref() == Some(editor)
        {
            views.editor = None;
            ready.detail = None;
            cx.notify();
        }
    }

    pub(crate) fn open_card(&mut self, id: &str, slot: Option<DeckSlot>, cx: &mut Context<Self>) {
        let Some(ready) = self.ready() else { return };
        let detail = match &ready.detail {
            Some(detail) => detail.clone(),
            None => {
                let catalog = ready.catalog.clone();
                let user = ready.user.as_ref().ok().map(|v| v.user.clone());
                let friends = ready.user.as_ref().ok().map(|v| v.friends.clone());
                let decoded = ready.decoded.clone();
                let detail = cx.new(|cx| CardDetailView::new(catalog, user, friends, decoded, cx));
                cx.subscribe(&detail, |this, _, event, cx| match event {
                    DetailEvent::Close => this.close_card(cx),
                    DetailEvent::Opened(id) => this.select(Some(id.clone()), cx),
                })
                .detach();
                ready.detail = Some(detail.clone());
                detail
            }
        };
        detail.update(cx, |detail, cx| detail.show_in(id, slot, cx));
        self.select(Some(id.to_string()), cx);
        cx.notify();
    }

    fn close_card(&mut self, cx: &mut Context<Self>) {
        if let Some(ready) = self.ready() {
            ready.detail = None;
        }
        self.select(None, cx);
        cx.notify();
    }

    /// Highlight the open card wherever it's listed.
    fn select(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        let Some(ready) = self.ready() else { return };
        ready
            .grid
            .update(cx, |grid, cx| grid.set_selected(id.clone(), cx));
        if let Some(page) = &ready.set_page {
            page.update(cx, |page, cx| page.set_selected(id.clone(), cx));
        }
        if let Ok(views) = &ready.user {
            views
                .collection
                .update(cx, |c, cx| c.set_selected(id.clone(), cx));
            views
                .friends_view
                .update(cx, |f, cx| f.set_selected(id.clone(), cx));
            if let Some(editor) = &views.editor {
                editor.update(cx, |e, cx| e.set_selected(id.clone(), cx));
            }
        }
    }

    fn render_tab_switcher(&self, tab: Tab, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let selected = Tab::ALL.iter().position(|t| *t == tab).unwrap_or(0);
        ui::segmented_padded(
            "tabs",
            &Tab::LABELS,
            selected,
            px(TAB_PADDING),
            move |i, window, cx| {
                let _ = this.update(cx, |this, cx| this.set_tab(Tab::ALL[i], window, cx));
            },
            cx,
        )
    }
}

impl Render for MooliganApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = match &self.content {
            Content::Ready(ready) => ready,
            Content::NoCatalog(error) => return no_catalog(error, cx).into_any_element(),
        };
        let tab = ready.tab;
        let switcher = self.render_tab_switcher(tab, cx);
        let Content::Ready(ready) = &self.content else {
            unreachable!()
        };

        // The grid lays out its columns from the width it gets; it's the
        // window minus the detail panel when one is open.
        let panel = if ready.detail.is_some() {
            px(PANEL_WIDTH)
        } else {
            px(0.)
        };
        let grid_width = window.viewport_size().width - panel;
        ready.grid.update(cx, |grid, _| grid.set_width(grid_width));
        if let Some(page) = &ready.set_page {
            page.update(cx, |page, cx| page.set_width(grid_width, cx));
        }

        let (center, end, problem) = if tab == Tab::Search {
            let search = ready.search.read(cx);
            let input = search.render_input().into_any_element();
            let summary = search.render_summary(cx).into_any_element();
            let problem = search.render_problem(cx).map(|problem| {
                div()
                    .px_4()
                    .py_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(problem)
            });
            (Some(input), Some(summary), problem)
        } else {
            (None, None, None)
        };

        let account = ready
            .user
            .as_ref()
            .ok()
            .and_then(|views| account_dialog::button(&views.account, cx));

        let body: AnyElement = match (tab, &ready.user) {
            (Tab::Search, _) => v_flex()
                .size_full()
                .child(ready.filters.clone())
                .child(div().flex_1().min_h_0().child(ready.grid.clone()))
                .into_any_element(),
            (Tab::Sets, _) => match &ready.set_page {
                Some(page) => page.clone().into_any_element(),
                None => ready.sets.clone().into_any_element(),
            },
            (Tab::Decks, Ok(views)) => match &views.editor {
                Some(editor) => editor.clone().into_any_element(),
                None => views.decks.clone().into_any_element(),
            },
            (Tab::Collection, Ok(views)) => views.collection.clone().into_any_element(),
            (Tab::Friends, Ok(views)) => views.friends_view.clone().into_any_element(),
            (_, Err(e)) => no_user_data(e, cx).into_any_element(),
        };

        let theme = cx.theme();
        v_flex()
            .size_full()
            .bg(theme.background)
            .on_action(
                cx.listener(|this, _: &ShowSearch, window, cx| {
                    this.set_tab(Tab::Search, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &ShowDecks, window, cx| this.set_tab(Tab::Decks, window, cx)),
            )
            .on_action(cx.listener(|this, _: &ShowCollection, window, cx| {
                this.set_tab(Tab::Collection, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowFriends, window, cx| {
                this.set_tab(Tab::Friends, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ShowSets, window, cx| this.set_tab(Tab::Sets, window, cx)),
            )
            .child(title_bar(
                Some(switcher),
                center,
                end.into_iter().chain(account),
                cx,
            ))
            .children(problem)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(div().flex_1().min_w_0().h_full().child(body))
                    .children(ready.detail.clone()),
            )
            .into_any_element()
    }
}

gpui_kit::actions!(
    mooligan,
    [ShowSearch, ShowDecks, ShowCollection, ShowFriends, ShowSets]
);

fn no_user_data(error: &str, cx: &Context<MooliganApp>) -> impl IntoElement {
    let theme = cx.theme();
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_2()
        .child(
            div()
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .child("Your decks and collection aren't available"),
        )
        .child(
            div()
                .max_w(px(560.))
                .text_sm()
                .text_center()
                .text_color(theme.muted_foreground)
                .child(format!("Couldn't open the user database: {error}")),
        )
        .child(
            div()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child("Point Mooligan at another file with --user-db <path> or MOOLIGAN_USER_DB."),
        )
}

fn no_catalog(error: &OpenError, cx: &Context<MooliganApp>) -> impl IntoElement {
    let theme = cx.theme();
    let (title, detail) = match error {
        OpenError::Missing(path) => (
            "No card catalog yet".to_string(),
            format!("Mooligan looked for it at {}.", path.display()),
        ),
        OpenError::Empty(path) => (
            "The card catalog is empty".to_string(),
            format!("{} has no cards.", path.display()),
        ),
        OpenError::Failed(path, e) => (
            "Couldn't open the card catalog".to_string(),
            format!("{}: {e}", path.display()),
        ),
    };
    let message = v_flex()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_3()
        .child(
            div()
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(
            div()
                .max_w(px(640.))
                .px_4()
                .text_center()
                .text_color(theme.muted_foreground)
                .child(detail),
        )
        .child("Download and import Scryfall's card data with:")
        .child(
            div()
                .px_3()
                .py_2()
                .rounded(theme.radius)
                .bg(theme.muted)
                .font_family(theme.mono_font_family.clone())
                .text_sm()
                .child("cargo run --release -p mooligan-cli -- import"),
        )
        .child(div().text_sm().text_color(theme.muted_foreground).child(
            "Then restart Mooligan, or point it at a catalog with --db <path> or MOOLIGAN_DB.",
        ));
    v_flex()
        .size_full()
        .bg(theme.background)
        .child(title_bar(None, None, None, cx))
        .child(message)
}

//! The main window's root view and router: a custom title bar with the
//! Home / Search / Decks / Collection / Friends / Sets switcher, the search box
//! on the Search tab, the button for the settings, and the account button,
//! which opens the profile. The current tab sits below the bar. An open
//! card covers both. Signing in replaces the whole window until dismissed.

use std::path::Path;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::base::{ReducedMotion, Transition, transition};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _, TitleBar, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Action, AnyElement, App, AppContext as _, Context, Div, Entity, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, KeyBinding, ParentElement as _, Render, Styled as _,
    Subscription, TitlebarOptions, WeakFocusHandle, Window, WindowOptions, div, point, px,
};
use scrollrack_core::model::Finish;
use scrollrack_core::news::Feed;
use scrollrack_core::refresh::{Part, Stage};
use scrollrack_core::sets::CardSet;

use crate::account_dialog;
use crate::buildable_view::{BuildableEvent, BuildableView, DeckSource};
use crate::card_data::CardData;
use crate::card_detail::{self, CardDetailView, DeckSlot, DetailEvent, Listed, Steps};
use crate::card_grid::{self, CardGrid, GridEvent};
use crate::catalog::{Catalog, OpenError};
use crate::collection_view::{CollectionEvent, CollectionView, Source};
use crate::deck_editor::{DeckEditor, EditorEvent, Preview};
use crate::decks_view::{DecksEvent, DecksView};
use crate::filter_bar::FilterBar;
use crate::friends::Friends;
use crate::friends_view::{FriendsEvent, FriendsView};
use crate::home_view::{HomeEvent, HomeView};
use crate::image_cache::LruImageCache;
use crate::preferences::{self, Preferences};
use crate::profile_view::{ProfileEvent, ProfileView};
use crate::public_view::{PublicDecksView, PublicEvent};
use crate::search_view::{SearchEvent, SearchView};
use crate::set_page::{SetPage, SetPageEvent};
use crate::sets_view::{SetsEvent, SetsView};
use crate::settings_view::SettingsView;
use crate::sign_in::{self, SignInPage};
use crate::sync::{self, AccountSync};
use crate::ui;
use crate::updates::{self, Updates};
use crate::user_data::UserData;

/// Decoded images kept in memory: a screenful of grid rows plus the open
/// card, with room to scroll back without re-decoding.
const DECODED_IMAGES: usize = 160;

/// Height of the title bar, which doubles as the search toolbar.
pub(crate) const TITLE_BAR_HEIGHT: f32 = 44.;
/// Width of the title bar's slot for the tab switcher, whose six tabs must
/// fit (checked by a test).
pub(crate) const TITLE_BAR_SIDE: f32 = 450.;
/// The narrowest window that leaves room for the search box beside the tabs.
pub(crate) const MIN_WINDOW_WIDTH: f32 = 1090.;
/// The search box's widest; it narrows with the window.
const SEARCH_WIDTH: f32 = 480.;
/// Width kept for the search summary, so the search box doesn't resize as the
/// summary changes.
const SUMMARY_WIDTH: f32 = 160.;
/// On the Search tab of a window narrower than this, the update button is a
/// short one: the search box needs the room.
const WIDE_UPDATE_BUTTON: f32 = 1300.;
/// Padding on either side of each tab in the switcher.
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
            title: Some("Scroll Rack".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(inset), px(inset))),
        }),
        ..base
    }
}

/// The window's title bar: `start` (the tab switcher, or the app name),
/// and, on the right, `search` (the search summary and box) and the `buttons`
/// for an update, the settings and the account. It drags the window, zooms it
/// on double click, and draws the window buttons on Windows and Linux.
fn title_bar(
    start: Option<AnyElement>,
    search: Option<(AnyElement, AnyElement)>,
    buttons: Vec<AnyElement>,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    let bar = TitleBar::new().h(px(TITLE_BAR_HEIGHT));
    // Clear the traffic lights, which sit further in than in a stock bar.
    #[cfg(target_os = "macos")]
    let bar = bar.pl(px(TITLE_BAR_HEIGHT - TRAFFIC_LIGHT_SIZE + 60.));
    bar.bg(theme.background)
        .border_color(theme.border)
        .child(
            h_flex()
                .w(px(TITLE_BAR_SIDE))
                .flex_shrink_0()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(match start {
                    Some(start) => title_bar_control(start).into_any_element(),
                    None => "Scroll Rack".into_any_element(),
                }),
        )
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .justify_end()
                .gap_2()
                .pr_3()
                .when_some(search, |bar, (summary, input)| {
                    bar.child(
                        h_flex()
                            .w(px(SUMMARY_WIDTH))
                            .flex_shrink_0()
                            .justify_end()
                            .child(summary),
                    )
                    .child(
                        title_bar_control(input)
                            .flex_1()
                            .min_w_0()
                            .max_w(px(SEARCH_WIDTH)),
                    )
                })
                .children(buttons.into_iter().map(title_bar_control)),
        )
}

/// Keeps `control` out of the area of the title bar that drags the window.
/// On Windows the system takes over a press in that area and keeps its
/// release, so nothing in it can be clicked.
fn title_bar_control(control: AnyElement) -> Div {
    div().flex_none().occlude().child(control)
}

/// The button that restarts the app into the version that was downloaded, if
/// there's one. Call it on every frame, so that it doesn't just pop up.
fn update_button(short: bool, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let updates = Updates::global(cx)?;
    let version = updates.read(cx).ready().cloned();
    let motion = cx.theme().motion_tokens().clone();
    let entrance = Transition::new(motion.duration_normal).easing(motion.easing_enter);
    let opacity = transition(
        ("update-ready", "opacity"),
        if version.is_some() { 1. } else { 0. },
        (entrance.clone()).reduced_motion(ReducedMotion::Continue),
        window,
        cx,
    );
    let offset = transition(
        ("update-ready", "offset"),
        px(if version.is_some() { 0. } else { -6. }),
        entrance,
        window,
        cx,
    );
    let version = version?;
    let button = ui::button("update-ready")
        .outline()
        // As high as the tabs.
        .h(px(26.))
        .label(match short {
            true => "Update",
            false => "Update ready · Restart",
        })
        .tooltip(format!("Restart Scroll Rack to install version {version}"))
        .on_click(|_, window, cx| updates::Action::Restart.run(window, cx));
    Some(
        div()
            .relative()
            .flex_none()
            .top(offset)
            .opacity(opacity)
            .child(button)
            .into_any_element(),
    )
}

/// What to show at launch (from the command line).
#[derive(Default)]
pub struct Startup {
    pub query: Option<String>,
    pub card: Option<String>,
    /// Without one: Search if there's a query, otherwise what's picked in the
    /// settings.
    pub tab: Option<Tab>,
    pub deck: Option<String>,
    /// A deck list to import through the import dialog (dev flag).
    pub import_deck: Option<String>,
}

/// The top-level sections, in switcher order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Home,
    Search,
    Decks,
    Collection,
    Friends,
    Sets,
    /// Not in the switcher: the account button opens it.
    Profile,
    /// Likewise, with a button of its own.
    Settings,
}

impl Tab {
    /// Those in the switcher.
    pub const SWITCHER: [Tab; 6] = [
        Tab::Home,
        Tab::Search,
        Tab::Decks,
        Tab::Collection,
        Tab::Friends,
        Tab::Sets,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Tab::Home => "Home",
            Tab::Search => "Search",
            Tab::Decks => "Decks",
            Tab::Collection => "Collection",
            Tab::Friends => "Friends",
            Tab::Sets => "Sets",
            Tab::Profile => "Profile",
            Tab::Settings => "Settings",
        }
    }

    /// What the setting for the first tab says.
    pub fn key(self) -> &'static str {
        match self {
            Tab::Home => "home",
            Tab::Search => "search",
            Tab::Decks => "decks",
            Tab::Collection => "collection",
            Tab::Friends => "friends",
            Tab::Sets => "sets",
            Tab::Profile => "profile",
            Tab::Settings => "settings",
        }
    }

    /// One of those in the switcher.
    pub fn from_key(key: &str) -> Option<Tab> {
        Tab::SWITCHER.into_iter().find(|tab| tab.key() == key)
    }

    /// The tab's button in the switcher.
    fn segment(self) -> ui::Segment {
        let icon: Option<&'static [u8]> = match self {
            Tab::Home => Some(include_bytes!("../assets/icons/home.svg")),
            Tab::Search => Some(include_bytes!("../assets/icons/search.svg")),
            Tab::Decks => Some(include_bytes!("../assets/icons/decks.svg")),
            Tab::Collection => Some(include_bytes!("../assets/icons/collection.svg")),
            Tab::Friends => Some(include_bytes!("../assets/icons/friends.svg")),
            Tab::Sets => Some(include_bytes!("../assets/icons/sets.svg")),
            Tab::Profile | Tab::Settings => None,
        };
        ui::Segment {
            label: self.label(),
            icon,
        }
    }
}

pub struct ScrollRackApp {
    content: Content,
    sign_in: Option<Entity<SignInPage>>,
    /// Has the focus when nothing in particular does: shortcuts only reach
    /// the app while something inside it is focused.
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

enum Content {
    Ready(Box<Ready>),
    NoCatalog(Box<Waiting>),
}

/// Opens the user's data, which takes the catalog.
pub type OpenUser = Box<dyn FnOnce() -> Result<(UserData, sync::Config), String>>;

/// Why there's no catalog, and what it takes to go on once there is.
struct Waiting {
    error: OpenError,
    /// `None` once taken.
    user: Option<OpenUser>,
    news: Feed,
    startup: Startup,
}

/// The pages of the Decks tab, besides that of a deck.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DecksPage {
    /// The user's.
    Own,
    /// Those there are cards for.
    Buildable,
    /// Those people let everyone see.
    Public,
}

/// The tabs of the user's own data, when the user database opened.
struct UserViews {
    user: UserData,
    decks: Entity<DecksView>,
    collection: Entity<CollectionView>,
    editor: Option<Entity<DeckEditor>>,
    /// Made when it's first opened. A search goes on behind other pages.
    buildable: Option<Entity<BuildableView>>,
    /// Likewise. It goes when the user signs out.
    public: Option<Entity<PublicDecksView>>,
    /// What the Decks tab shows, below the editor.
    decks_page: DecksPage,
    account: Entity<AccountSync>,
    friends: Entity<Friends>,
    friends_view: Entity<FriendsView>,
    profile: Entity<ProfileView>,
    settings: Entity<SettingsView>,
}

struct Ready {
    catalog: Catalog,
    decoded: Entity<LruImageCache>,
    tab: Tab,
    home: Entity<HomeView>,
    search: Entity<SearchView>,
    filters: Entity<FilterBar>,
    grid: Entity<CardGrid>,
    sets: Entity<SetsView>,
    set_page: Option<Entity<SetPage>>,
    user: Result<UserViews, String>,
    open_card: Option<OpenCard>,
}

/// The card shown over the page.
struct OpenCard {
    view: Entity<CardDetailView>,
    /// The card listed that it was opened as. The one shown can be another
    /// printing.
    id: String,
    /// The finish it was listed in, if the list says.
    finish: Option<Finish>,
    /// Where that was in the list, if it's in one.
    at: Option<usize>,
    /// What had the focus before.
    focus: Option<WeakFocusHandle>,
}

/// Where the cards before and after `card` are in `listed`. `at` is where it
/// was last: it may be listed more than once, or not anymore.
fn neighbors(
    listed: &[Listed],
    card: &Listed,
    at: Option<usize>,
) -> (Option<usize>, Option<usize>) {
    let here = |i: &usize| listed[*i] == *card;
    let last = at.unwrap_or(0);
    match (0..listed.len())
        .filter(here)
        .min_by_key(|i| i.abs_diff(last))
    {
        Some(at) => (
            (0..at).rev().find(|i| !here(i)),
            (at + 1..listed.len()).find(|i| !here(i)),
        ),
        // The one after it took its place.
        None => at.map_or((None, None), |at| {
            let previous = at.min(listed.len()).checked_sub(1);
            (previous, (at < listed.len()).then_some(at))
        }),
    }
}

impl Ready {
    /// The cards on the page along with the one opened, in order. `slot` says
    /// whether that was opened as one of a deck's.
    fn listed(&self, card_id: &str, slot: bool, cx: &App) -> Vec<Listed> {
        let ids = match (self.tab, &self.user) {
            (Tab::Home, _) => self.home.read(cx).card_ids(),
            (Tab::Search, _) => self.grid.read(cx).card_ids(),
            (Tab::Sets, _) => {
                (self.set_page.as_ref()).map_or_else(Vec::new, |page| page.read(cx).card_ids(cx))
            }
            (Tab::Decks, Ok(UserViews { editor, .. })) => {
                return (editor.as_ref())
                    .map_or_else(Vec::new, |e| e.read(cx).listed(card_id, slot, cx));
            }
            (Tab::Collection, Ok(views)) => return views.collection.read(cx).listed(),
            (Tab::Friends, Ok(views)) => return views.friends_view.read(cx).listed(cx),
            (Tab::Profile, Ok(views)) => return views.profile.read(cx).listed(),
            (Tab::Settings, Ok(_)) | (_, Err(_)) => Vec::new(),
        };
        ids.into_iter().map(Listed::new).collect()
    }

    /// What the open card is listed as, and the list.
    fn listed_card(&self, cx: &App) -> Option<(Vec<Listed>, Listed)> {
        let open = self.open_card.as_ref()?;
        let card = match open.view.read(cx).slot() {
            Some(DeckSlot { slot, .. }) => Listed::of_slot(slot.clone()),
            None => Listed {
                finish: open.finish,
                ..Listed::new(open.id.clone())
            },
        };
        let listed = self.listed(&card.card_id, card.slot.is_some(), cx);
        Some((listed, card))
    }

    /// Have the open card, which isn't a deck slot's, be the one listed with
    /// this printing, in the same finish if there's one. Whether it's listed.
    fn relist(&mut self, id: &str, cx: &App) -> bool {
        let listed = self.listed(id, false, cx);
        let Some(open) = &mut self.open_card else {
            return false;
        };
        let card = (listed.into_iter())
            .filter(|c| c.card_id == id)
            .min_by_key(|c| c.finish != open.finish);
        let Some(card) = card else { return false };
        open.id = card.card_id;
        open.finish = card.finish;
        true
    }
}

impl ScrollRackApp {
    pub fn new(
        catalog: Result<Catalog, OpenError>,
        user: OpenUser,
        news: Feed,
        mut startup: Startup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let catalog = match catalog {
            Ok(catalog) => Ok((catalog, user())),
            Err(error) => Err((error, user)),
        };
        // Before the views, which go by them.
        if let Ok((_, Ok((user, _)))) = &catalog {
            Preferences::load(user).apply(window, cx);
        }
        // Follow the system's light/dark appearance, now and when it changes.
        preferences::apply_theme(window, cx);
        let mut subscriptions = vec![cx.observe_window_appearance(window, |_, window, cx| {
            preferences::apply_theme(window, cx);
        })];
        if let Some(updates) = Updates::global(cx) {
            subscriptions.push(cx.observe(&updates, |_, _, cx| cx.notify()));
        }
        // Settings are saved in the background. There may be no later for that.
        subscriptions.push(cx.on_app_quit(|this, _| {
            if let Some(ready) = this.ready()
                && let Ok(views) = &ready.user
                && let Err(e) = views.user.save_settings()
            {
                eprintln!("can't save the settings: {e}");
            }
            async {}
        }));
        // What had the focus was closed. A dialog looks after its own.
        subscriptions.push(cx.on_focus_lost(window, |this, window, cx| {
            if !window.has_active_dialog(cx) {
                let card = this.ready().and_then(|r| r.open_card.as_ref());
                let card = card.map(|card| card.view.read(cx).focus_handle().clone());
                card.as_ref().unwrap_or(&this.focus).focus(window, cx);
            }
        }));

        let content = match catalog {
            Ok((catalog, user)) => {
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
                    SearchEvent::Updated(cards) => {
                        if let Some(ready) = this.ready() {
                            ready
                                .grid
                                .update(cx, |grid, cx| grid.update_cards(cards.clone(), cx));
                        }
                    }
                }));
                subscriptions.push(cx.observe(&grid, |this, _, cx| this.list_changed(cx)));
                subscriptions.push(
                    cx.subscribe_in(&grid, window, |this, _, event, window, cx| match event {
                        GridEvent::Open(card) => this.open_card(&card.id, None, None, window, cx),
                    }),
                );
                let user = user.map(|(user, account)| {
                    Self::user_views(
                        user,
                        catalog.clone(),
                        account,
                        &decoded,
                        &mut subscriptions,
                        window,
                        cx,
                    )
                });
                let own = user.as_ref().ok().map(|views| views.user.clone());
                let sets = cx.new(|cx| SetsView::new(catalog.clone(), own, window, cx));
                subscriptions.push(
                    cx.subscribe_in(&sets, window, |this, _, event, window, cx| match event {
                        SetsEvent::Open(set) => this.open_set(set.clone(), window, cx),
                    }),
                );
                let home = cx.new(|cx| {
                    let user = (user.as_ref().ok()).map(|v| (v.user.clone(), v.friends.clone()));
                    HomeView::new(catalog.clone(), user, news, decoded.clone(), cx)
                });
                subscriptions.push(cx.observe(&home, |this, _, cx| this.list_changed(cx)));
                subscriptions.push(
                    cx.subscribe_in(&home, window, |this, _, event, window, cx| {
                        this.home_event(event, window, cx)
                    }),
                );
                subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
                    if window.is_window_active()
                        && let Some(ready) = this.ready()
                        && ready.tab == Tab::Home
                    {
                        ready.home.update(cx, |home, cx| home.show(cx));
                    }
                }));
                Content::Ready(Box::new(Ready {
                    catalog,
                    decoded,
                    tab: Tab::Home,
                    home,
                    search,
                    filters,
                    grid,
                    sets,
                    set_page: None,
                    user,
                    open_card: None,
                }))
            }
            Err((error, user)) => {
                if let Some(data) = CardData::global(cx) {
                    subscriptions.push(cx.observe_in(&data, window, Self::card_data_changed));
                    // The app was updated. There's nothing to decide, and
                    // nothing else to do meanwhile.
                    if matches!(error, OpenError::Outdated(_)) {
                        data.update(cx, |data, cx| data.update_now(Part::Cards, cx));
                    }
                }
                Content::NoCatalog(Box::new(Waiting {
                    error,
                    user: Some(user),
                    news,
                    startup: std::mem::take(&mut startup),
                }))
            }
        };

        let mut this = Self {
            content,
            sign_in: None,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        if let Some(ready) = this.ready()
            && let Some(query) = &startup.query
        {
            let search = ready.search.clone();
            search.update(cx, |search, cx| search.set_query(query, window, cx));
        }
        let tab = startup.tab.unwrap_or(match startup.query {
            Some(_) => Tab::Search,
            None => Preferences::current(cx).start,
        });
        this.set_tab(tab, window, cx);
        if let Some(deck) = startup.deck {
            this.set_tab(Tab::Decks, window, cx);
            this.open_deck(deck, window, cx);
        }
        if let Some(id) = &startup.card {
            this.open_card(id, None, None, window, cx);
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

    fn home_event(&mut self, event: &HomeEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            HomeEvent::OpenSet(set) => {
                self.set_tab(Tab::Sets, window, cx);
                self.open_set(set.clone(), window, cx);
            }
            HomeEvent::OpenDeck(id) => {
                self.set_tab(Tab::Decks, window, cx);
                self.open_deck(id.clone(), window, cx);
            }
            HomeEvent::OpenCard(id) => self.open_card(id, None, None, window, cx),
            HomeEvent::Show(tab) => self.show_list(*tab, window, cx),
            // The Decks tab opens the deck once there is one.
            HomeEvent::NewDeck | HomeEvent::ImportDeck => {
                let Some(ready) = self.ready() else { return };
                let Ok(views) = &ready.user else { return };
                views.decks.clone().update(cx, |decks, cx| {
                    if matches!(event, HomeEvent::NewDeck) {
                        decks.new_deck(window, cx);
                    } else {
                        decks.open_import(window, cx);
                    }
                });
            }
        }
    }

    /// Go to a tab, and there to the list of everything rather than the deck
    /// or set that was open.
    fn show_list(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ready) = self.ready() {
            match (tab, &mut ready.user) {
                (Tab::Decks, Ok(views)) => {
                    views.editor = None;
                    views.decks_page = DecksPage::Own;
                }
                (Tab::Sets, _) => ready.set_page = None,
                _ => {}
            }
        }
        self.set_tab(tab, window, cx);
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
        catalog: Catalog,
        account: sync::Config,
        decoded: &Entity<LruImageCache>,
        subscriptions: &mut Vec<Subscription>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> UserViews {
        let account = cx.new(|cx| AccountSync::new(user.clone(), account, cx));
        let friends = cx.new(|cx| Friends::new(account.clone(), user.clone(), cx));
        let decks = cx.new(|cx| DecksView::new(user.clone(), friends.clone(), decoded.clone(), cx));
        let collection = cx
            .new(|cx| CollectionView::new(user.clone(), Source::Own, decoded.clone(), window, cx));
        subscriptions.push(cx.observe(&collection, |this, _, cx| this.list_changed(cx)));
        subscriptions.push(cx.subscribe_in(
            &decks,
            window,
            |this, _, event, window, cx| match event {
                DecksEvent::Open(id) => this.open_deck(id.clone(), window, cx),
                DecksEvent::Build => this.open_buildable(window, cx),
                DecksEvent::Public => this.open_public(window, cx),
            },
        ));
        subscriptions.push(
            cx.subscribe_in(
                &collection,
                window,
                |this, _, event, window, cx| match event {
                    CollectionEvent::OpenCard { card_id, finish } => {
                        this.open_card(card_id, None, Some(*finish), window, cx)
                    }
                },
            ),
        );
        subscriptions.push(cx.subscribe_in(&account, window, {
            let friends = friends.clone();
            move |this, _, _: &sign_in::Requested, window, cx| {
                this.show_sign_in(friends.clone(), window, cx);
            }
        }));
        // An account has to have a username, also one that was signed in to
        // without this page, or whose page was closed with the app.
        subscriptions.push(
            cx.observe_in(&friends, window, |this, friends, window, cx| {
                if this.sign_in.is_none()
                && friends.read(cx).needs_username()
                // What's being done there comes first; asked after a later
                // refresh.
                && !window.has_active_dialog(cx)
                {
                    this.show_sign_in(friends.clone(), window, cx);
                }
            }),
        );
        subscriptions.push(cx.observe(&account, |this, account, cx| {
            // A profile is an account's, so its page goes with the sign-in, and
            // so do other people's decks.
            // The focus stays: this may come from the account dialog.
            if account.read(cx).link().is_none()
                && let Some(ready) = this.ready()
            {
                if ready.tab == Tab::Profile {
                    ready.tab = Tab::Home;
                    ready.home.update(cx, |home, cx| home.show(cx));
                }
                if let Ok(views) = &mut ready.user {
                    views.public = None;
                    if views.decks_page == DecksPage::Public {
                        views.decks_page = DecksPage::Own;
                    }
                    let someones = |e: &Entity<DeckEditor>| e.read(cx).standing().is_some();
                    if views.editor.as_ref().is_some_and(someones) {
                        views.editor = None;
                        ready.open_card = None;
                    }
                }
            }
            cx.notify();
        }));
        subscriptions.push(cx.observe_window_activation(window, {
            let account = account.clone();
            move |_, window, cx| {
                if window.is_window_active() {
                    account.update(cx, |account, cx| account.focused(cx));
                }
            }
        }));
        let friends_view = cx
            .new(|cx| FriendsView::new(friends.clone(), user.clone(), decoded.clone(), window, cx));
        subscriptions.push(cx.observe(&friends_view, |this, _, cx| this.list_changed(cx)));
        subscriptions.push(
            cx.subscribe_in(
                &friends_view,
                window,
                |this, _, event, window, cx| match event {
                    FriendsEvent::OpenCard { card_id, finish } => {
                        this.open_card(card_id, None, Some(*finish), window, cx)
                    }
                },
            ),
        );
        let profile =
            cx.new(|cx| ProfileView::new(user.clone(), friends.clone(), decoded.clone(), cx));
        subscriptions.push(cx.observe(&profile, |this, _, cx| this.list_changed(cx)));
        subscriptions.push(
            cx.subscribe_in(&profile, window, |this, _, event, window, cx| match event {
                ProfileEvent::OpenDeck(id) => {
                    this.set_tab(Tab::Decks, window, cx);
                    this.open_deck(id.clone(), window, cx);
                }
                ProfileEvent::OpenCard { card_id, finish } => {
                    this.open_card(card_id, None, Some(*finish), window, cx)
                }
                ProfileEvent::Show(tab) => this.show_list(*tab, window, cx),
            }),
        );
        let settings = cx.new(|cx| SettingsView::new(user.clone(), catalog, cx));
        UserViews {
            user,
            decks,
            collection,
            editor: None,
            buildable: None,
            public: None,
            decks_page: DecksPage::Own,
            account,
            friends,
            friends_view,
            profile,
            settings,
        }
    }

    /// Sign-in takes over the window without changing the open tab. Signed in,
    /// it asks for the username the account lacks.
    fn show_sign_in(
        &mut self,
        friends: Entity<Friends>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let account = friends.read(cx).account().clone();
        let signed_in = account.read(cx).link().is_some();
        let before = window.focused(cx).map(|focus| focus.downgrade());
        let page = cx.new(|cx| SignInPage::new(friends, self.focus.clone(), window, cx));
        cx.subscribe_in(&page, window, move |this, page, _, window, cx| {
            // It can say so more than once.
            if this.sign_in.as_ref() != Some(page) {
                return;
            }
            this.sign_in = None;
            let focus = before.as_ref().and_then(|focus| focus.upgrade());
            focus.as_ref().unwrap_or(&this.focus).focus(window, cx);
            if !signed_in && account.read(cx).link().is_some() {
                account_dialog::open(&account, window, cx);
            }
            cx.notify();
        })
        .detach();
        self.sign_in = Some(page);
        cx.notify();
    }

    /// Open for real if that's the catalog the app was waiting for.
    fn card_data_changed(
        &mut self,
        data: Entity<CardData>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Content::NoCatalog(waiting) = &mut self.content
            && let Some(catalog) = data.read(cx).catalog().cloned()
            && let Some(user) = waiting.user.take()
        {
            let news = waiting.news.clone();
            let startup = std::mem::take(&mut waiting.startup);
            *self = Self::new(Ok(catalog), user, news, startup, window, cx);
        }
        cx.notify();
    }

    fn ready(&mut self) -> Option<&mut Ready> {
        match &mut self.content {
            Content::Ready(ready) => Some(ready),
            Content::NoCatalog(_) => None,
        }
    }

    #[cfg(test)]
    pub fn tab(&self) -> Tab {
        match &self.content {
            Content::Ready(ready) => ready.tab,
            Content::NoCatalog(_) => panic!("no catalog"),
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
    pub fn collection(&self) -> Entity<CollectionView> {
        self.user_views_for_test().collection.clone()
    }

    #[cfg(test)]
    pub fn friends_view(&self) -> Entity<FriendsView> {
        self.user_views_for_test().friends_view.clone()
    }

    #[cfg(test)]
    pub fn profile(&self) -> Entity<ProfileView> {
        self.user_views_for_test().profile.clone()
    }

    #[cfg(test)]
    pub fn set_page(&self) -> Option<Entity<SetPage>> {
        match &self.content {
            Content::Ready(ready) => ready.set_page.clone(),
            Content::NoCatalog(_) => None,
        }
    }

    #[cfg(test)]
    pub fn editor(&self) -> Option<Entity<DeckEditor>> {
        self.user_views_for_test().editor.clone()
    }

    #[cfg(test)]
    pub fn public_decks(&self) -> Entity<PublicDecksView> {
        self.user_views_for_test().public.clone().unwrap()
    }

    #[cfg(test)]
    pub fn detail(&self) -> Option<Entity<CardDetailView>> {
        match &self.content {
            Content::Ready(ready) => ready.open_card.as_ref().map(|card| card.view.clone()),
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
        self.close_card(window, cx);
        let focus = self.focus.clone();
        let Some(ready) = self.ready() else { return };
        if ready.tab == tab {
            // Clicking Decks again goes back to the deck list.
            if tab == Tab::Decks
                && let Ok(user) = &mut ready.user
            {
                user.editor = None;
                user.decks_page = DecksPage::Own;
            }
            // Likewise for Sets.
            if tab == Tab::Sets {
                ready.set_page = None;
            }
        }
        ready.tab = tab;
        // Unless the tab has something better to focus.
        window.focus(&focus, cx);
        if tab == Tab::Home {
            ready.home.update(cx, |home, cx| home.show(cx));
        }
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
        if tab == Tab::Profile
            && let Ok(views) = &ready.user
        {
            views.profile.update(cx, |profile, cx| profile.show(cx));
        }
        if tab == Tab::Settings
            && let Ok(views) = &ready.user
        {
            views.settings.update(cx, |settings, cx| settings.show(cx));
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
            SetPageEvent::OpenCard(id) => this.open_card(id, None, None, window, cx),
        })
        .detach();
        page.update(cx, |page, cx| page.focus(window, cx));
        ready.set_page = Some(page);
        cx.notify();
    }

    fn close_set(&mut self, page: &Entity<SetPage>, window: &mut Window, cx: &mut Context<Self>) {
        self.close_card(window, cx);
        if let Some(ready) = self.ready()
            && ready.set_page.as_ref() == Some(page)
        {
            ready.set_page = None;
            let sets = ready.sets.clone();
            sets.update(cx, |sets, cx| sets.show(window, cx));
            cx.notify();
        }
    }

    pub(crate) fn open_deck(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ready) = self.ready() else { return };
        let (catalog, decoded) = (ready.catalog.clone(), ready.decoded.clone());
        let Ok(views) = &mut ready.user else { return };
        let (user, friends) = (views.user.clone(), views.friends.clone());
        let editor = cx.new(|cx| DeckEditor::new(user, friends, catalog, id, decoded, window, cx));
        self.show_editor(editor, window, cx);
    }

    /// A deck that isn't the user's, in the same page as theirs.
    fn open_preview(&mut self, preview: Preview, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ready) = self.ready() else { return };
        let (catalog, decoded) = (ready.catalog.clone(), ready.decoded.clone());
        let Ok(views) = &mut ready.user else { return };
        let (user, friends) = (views.user.clone(), views.friends.clone());
        let editor =
            cx.new(|cx| DeckEditor::preview(user, friends, catalog, preview, decoded, window, cx));
        self.show_editor(editor, window, cx);
    }

    fn show_editor(
        &mut self,
        editor: Entity<DeckEditor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.subscribe_in(
            &editor,
            window,
            |this, editor, event, window, cx| match event {
                EditorEvent::Back => this.close_deck(editor, window, cx),
                EditorEvent::Open(id) => this.open_deck(id.clone(), window, cx),
                EditorEvent::OpenCard(card) => {
                    let deck_id = editor.read(cx).deck_id().to_string();
                    let slot = card.slot.clone().map(|slot| DeckSlot { deck_id, slot });
                    this.open_card(&card.card_id, slot, card.finish, window, cx);
                }
            },
        )
        .detach();
        cx.observe(&editor, |this, _, cx| this.list_changed(cx))
            .detach();
        self.close_card(window, cx);
        let Some(ready) = self.ready() else { return };
        let Ok(views) = &mut ready.user else { return };
        views.editor = Some(editor);
        ready.tab = Tab::Decks;
        cx.notify();
    }

    fn open_buildable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = cx.try_global::<DeckSource>().cloned() else {
            return;
        };
        let Some(ready) = self.ready() else { return };
        let decoded = ready.decoded.clone();
        let Ok(views) = &mut ready.user else { return };
        views.decks_page = DecksPage::Buildable;
        if views.buildable.is_none() {
            let user = views.user.clone();
            let view = cx.new(|cx| BuildableView::new(user, source, decoded, window, cx));
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                BuildableEvent::Preview(preview) => this.open_preview(preview.clone(), window, cx),
                BuildableEvent::Back => {
                    if let Some(ready) = this.ready()
                        && let Ok(views) = &mut ready.user
                    {
                        views.decks_page = DecksPage::Own;
                        cx.notify();
                    }
                }
            })
            .detach();
            views.buildable = Some(view);
        }
        cx.notify();
    }

    fn open_public(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ready) = self.ready() else { return };
        let decoded = ready.decoded.clone();
        let Ok(views) = &mut ready.user else { return };
        views.decks_page = DecksPage::Public;
        if let Some(view) = &views.public {
            // As it was left, until what's new is there.
            view.update(cx, |view, cx| view.reload(cx));
        } else {
            let (user, friends) = (views.user.clone(), views.friends.clone());
            let view = cx.new(|cx| PublicDecksView::new(user, friends, decoded, window, cx));
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                PublicEvent::Open(id) => this.open_deck(id.clone(), window, cx),
                PublicEvent::Preview(preview) => this.open_preview(preview.clone(), window, cx),
                PublicEvent::Back => {
                    if let Some(ready) = this.ready()
                        && let Ok(views) = &mut ready.user
                    {
                        views.decks_page = DecksPage::Own;
                        cx.notify();
                    }
                }
            })
            .detach();
            views.public = Some(view);
        }
        cx.notify();
    }

    fn close_deck(
        &mut self,
        editor: &Entity<DeckEditor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_card(window, cx);
        if let Some(ready) = self.ready()
            && let Ok(views) = &mut ready.user
            && views.editor.as_ref() == Some(editor)
        {
            if let Some(view) = views.public.clone()
                && let Some((owner, deck, stats)) = editor.read(cx).standing()
            {
                let (owner, deck) = (owner.to_string(), deck.to_string());
                view.update(cx, |view, cx| view.set_stats(&owner, &deck, stats, cx));
            }
            views.editor = None;
            cx.notify();
        }
    }

    /// Show a card over the page, opened from deck slot `slot` (or from
    /// anywhere else), in the `finish` it's listed in there.
    pub(crate) fn open_card(
        &mut self,
        id: &str,
        slot: Option<DeckSlot>,
        finish: Option<Finish>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focused = window.focused(cx).map(|focus| focus.downgrade());
        let Some(ready) = self.ready() else { return };
        if ready.open_card.is_none() {
            let catalog = ready.catalog.clone();
            let user = ready.user.as_ref().ok().map(|v| v.user.clone());
            let friends = ready.user.as_ref().ok().map(|v| v.friends.clone());
            let decoded = ready.decoded.clone();
            let view =
                cx.new(|cx| CardDetailView::new(catalog, user, friends, decoded, window, cx));
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                DetailEvent::Close => this.close_card(window, cx),
                DetailEvent::Step { forward } => this.step_card(*forward, window, cx),
                DetailEvent::Opened(id) => this.printing_opened(id, cx),
            })
            .detach();
            view.read(cx).focus_handle().clone().focus(window, cx);
            ready.open_card = Some(OpenCard {
                view,
                id: String::new(),
                finish: None,
                at: None,
                focus: focused,
            });
        }
        self.show_card(id, slot, finish, None, window, cx);
    }

    /// Show another card in the open one's place, listed at `at` if that's
    /// known.
    fn show_card(
        &mut self,
        id: &str,
        slot: Option<DeckSlot>,
        finish: Option<Finish>,
        at: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ready) = self.ready() else { return };
        let Some(open) = &mut ready.open_card else {
            return;
        };
        open.id = id.to_string();
        open.finish = finish;
        open.at = at;
        open.view
            .update(cx, |view, cx| view.show_in(id, slot, finish, window, cx));
        self.find_card(cx);
        self.select(Some(id.to_string()), cx);
        cx.notify();
    }

    /// Another printing of the open card is shown.
    fn printing_opened(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(ready) = self.ready() else { return };
        let slot = (ready.open_card.as_ref()).is_some_and(|c| c.view.read(cx).slot().is_some());
        // From one that isn't listed, it goes on from the one that is.
        if !slot && ready.relist(id, cx) {
            self.find_card(cx);
        }
        self.select(Some(id.to_string()), cx);
    }

    /// The page's list may have changed below the open card.
    fn list_changed(&mut self, cx: &mut Context<Self>) {
        let Some(ready) = self.ready() else { return };
        let Some(open) = &ready.open_card else { return };
        let view = open.view.read(cx);
        // A printing that wasn't listed when it was picked may be now, or only
        // in another finish than it was.
        if view.slot().is_none() {
            let shown = view.card_id().to_string();
            ready.relist(&shown, cx);
        }
        self.find_card(cx);
    }

    /// Look up where the open card is in the page's list, and tell it whether
    /// there are cards before and after it.
    fn find_card(&mut self, cx: &mut Context<Self>) {
        let Some(ready) = self.ready() else { return };
        let Some((listed, card)) = ready.listed_card(cx) else {
            return;
        };
        let Some(open) = &mut ready.open_card else {
            return;
        };
        let last = open.at.unwrap_or(0);
        let at = (0..listed.len())
            .filter(|i| listed[*i] == card)
            .min_by_key(|i| i.abs_diff(last));
        open.at = at.or(open.at);
        // It may have been the last one there.
        let at = open.at.filter(|_| !listed.is_empty());
        let steps = at.map(|at| {
            let (previous, next) = neighbors(&listed, &card, Some(at));
            let card = |ix: usize| listed[ix].clone();
            Steps {
                previous: previous.map(card),
                next: next.map(card),
                at: at.min(listed.len().saturating_sub(1)),
                of: listed.len(),
            }
        });
        open.view.update(cx, |view, cx| view.set_steps(steps, cx));
    }

    /// Go to the card listed after the open one, or before it.
    fn step_card(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ready) = self.ready() else { return };
        let Some((listed, card)) = ready.listed_card(cx) else {
            return;
        };
        let Some(open) = &ready.open_card else { return };
        let deck_id = (open.view.read(cx).slot()).map(|slot| slot.deck_id.clone());
        let (previous, next) = neighbors(&listed, &card, open.at);
        let Some(to) = (if forward { next } else { previous }) else {
            // The list got shorter.
            return self.find_card(cx);
        };
        let card = listed[to].clone();
        let slot = (deck_id.zip(card.slot)).map(|(deck_id, slot)| DeckSlot { deck_id, slot });
        self.show_card(&card.card_id, slot, card.finish, Some(to), window, cx);
    }

    fn close_card(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.ready().and_then(|ready| ready.open_card.take()) else {
            return;
        };
        let before = open.focus.and_then(|focus| focus.upgrade());
        before.unwrap_or(self.focus.clone()).focus(window, cx);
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

    fn render_tab_switcher(
        &self,
        tab: Tab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.entity().downgrade();
        let selected = Tab::SWITCHER.iter().position(|t| *t == tab);
        ui::segmented_sliding(
            "tabs",
            &Tab::SWITCHER.map(Tab::segment),
            selected,
            px(TAB_PADDING),
            move |i, window, cx| {
                let _ = this.update(cx, |this, cx| this.set_tab(Tab::SWITCHER[i], window, cx));
            },
            window,
            cx,
        )
    }
}

impl Render for ScrollRackApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(page) = &self.sign_in {
            return page.clone().into_any_element();
        }
        let ready = match &self.content {
            Content::Ready(ready) => ready,
            Content::NoCatalog(waiting) => {
                return no_catalog(&waiting.error, cx).into_any_element();
            }
        };
        let tab = ready.tab;
        let switcher = self.render_tab_switcher(tab, window, cx);
        let Content::Ready(ready) = &self.content else {
            unreachable!()
        };

        // The pages lay out their columns from the width they get.
        let width = window.viewport_size().width;
        ready.grid.update(cx, |grid, _| grid.set_width(width));
        ready.home.update(cx, |home, _| home.set_width(width));
        if let Some(page) = &ready.set_page {
            page.update(cx, |page, cx| page.set_width(width, cx));
        }
        if let Ok(views) = &ready.user {
            (views.profile).update(cx, |profile, _| profile.set_width(width));
            (views.collection).update(cx, |collection, _| collection.set_width(width));
            (views.friends_view).update(cx, |friends, cx| friends.set_width(width, cx));
            (views.decks).update(cx, |decks, _| decks.set_width(width));
            if let Some(buildable) = &views.buildable {
                buildable.update(cx, |buildable, _| buildable.set_width(width));
            }
            if let Some(public) = &views.public {
                public.update(cx, |public, _| public.set_width(width));
            }
            if let Some(editor) = &views.editor {
                editor.update(cx, |editor, _| editor.set_width(width));
            }
        }

        let (search, problem) = if tab == Tab::Search {
            let search = ready.search.read(cx);
            let input = search.render_input().into_any_element();
            let summary = search.render_summary(cx).into_any_element();
            let problem = search.render_problem(cx).map(|problem| {
                div()
                    .px(px(card_grid::PADDING))
                    .py_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(problem)
            });
            (Some((summary, input)), problem)
        } else {
            (None, None)
        };

        let account = ready.user.as_ref().ok().and_then(|views| {
            let this = cx.entity().downgrade();
            let show_profile = move |window: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |this, cx| this.set_tab(Tab::Profile, window, cx));
            };
            account_dialog::button(&views.account, tab == Tab::Profile, show_profile, cx)
        });
        let settings = ready.user.is_ok().then(|| {
            Button::new("settings-button")
                .ghost()
                .small()
                .selected(tab == Tab::Settings)
                .icon(Icon::new(AssetIcon::Settings).text_color(cx.theme().muted_foreground))
                .accessibility_label("Settings")
                .tooltip("Settings")
                .on_click(
                    cx.listener(|this, _, window, cx| this.set_tab(Tab::Settings, window, cx)),
                )
                .into_any_element()
        });
        let short = tab == Tab::Search && width < px(WIDE_UPDATE_BUTTON);
        let update = update_button(short, window, cx);
        let buttons = (update.into_iter())
            .chain(settings)
            .chain(account)
            .collect();

        let body: AnyElement = match (tab, &ready.user) {
            // Without them it would look as if there were no decks.
            (Tab::Home, Ok(_)) => ready.home.clone().into_any_element(),
            (Tab::Search, _) => v_flex()
                .size_full()
                .child(ready.filters.clone())
                .child(div().flex_1().min_h_0().child(ready.grid.clone()))
                .into_any_element(),
            (Tab::Sets, _) => match &ready.set_page {
                Some(page) => page.clone().into_any_element(),
                None => ready.sets.clone().into_any_element(),
            },
            (Tab::Decks, Ok(views)) => {
                let page = match views.decks_page {
                    _ if views.editor.is_some() => {
                        views.editor.clone().map(|e| e.into_any_element())
                    }
                    DecksPage::Own => None,
                    DecksPage::Buildable => views.buildable.clone().map(|v| v.into_any_element()),
                    DecksPage::Public => views.public.clone().map(|v| v.into_any_element()),
                };
                page.unwrap_or_else(|| views.decks.clone().into_any_element())
            }
            (Tab::Collection, Ok(views)) => views.collection.clone().into_any_element(),
            (Tab::Friends, Ok(views)) => views.friends_view.clone().into_any_element(),
            (Tab::Profile, Ok(views)) => views.profile.clone().into_any_element(),
            (Tab::Settings, Ok(views)) => views.settings.clone().into_any_element(),
            (_, Err(e)) => no_user_data(e, cx).into_any_element(),
        };

        let theme = cx.theme();
        v_flex()
            .size_full()
            .bg(theme.background)
            // On an element without a size, as clicking anywhere in one that
            // tracks a focus takes the focus from the search box.
            .child(div().absolute().size_0().track_focus(&self.focus))
            .on_action(
                cx.listener(|this, _: &ShowHome, window, cx| this.set_tab(Tab::Home, window, cx)),
            )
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
            .on_action(cx.listener(|this, _: &ShowSettings, window, cx| {
                this.set_tab(Tab::Settings, window, cx)
            }))
            .child(title_bar(Some(switcher), search, buttons, cx))
            .children(problem)
            .child(div().flex_1().min_h_0().w_full().child(body))
            // Over the title bar too.
            .children(ready.open_card.as_ref().map(|card| card.view.clone()))
            .into_any_element()
    }
}

gpui_kit::actions!(
    scrollrack,
    [
        ShowHome,
        ShowSearch,
        ShowDecks,
        ShowCollection,
        ShowFriends,
        ShowSets,
        ShowSettings
    ]
);

/// A shortcut with Cmd on macOS and Ctrl elsewhere, where Cmd would be the
/// Windows key. `KeyBinding::new` can't tell them apart: it panics on
/// `secondary-`.
pub fn shortcut(key: &str, action: impl Action, cx: &App) -> KeyBinding {
    let keys = format!("secondary-{key}");
    KeyBinding::load(&keys, Box::new(action), None, false, None, cx).expect("a valid shortcut")
}

/// The shortcuts for switching tabs, for the settings, and for the open card.
pub fn bind_keys(cx: &mut App) {
    card_detail::bind_keys(cx);
    cx.bind_keys([
        shortcut("1", ShowHome, cx),
        shortcut("2", ShowSearch, cx),
        shortcut("3", ShowDecks, cx),
        shortcut("4", ShowCollection, cx),
        shortcut("5", ShowFriends, cx),
        shortcut("6", ShowSets, cx),
        shortcut(",", ShowSettings, cx),
    ]);
}

fn no_user_data(error: &str, cx: &Context<ScrollRackApp>) -> impl IntoElement {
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
                .child(format!("Couldn't open the user database: {error}.")),
        )
        .child(div().text_sm().text_color(theme.muted_foreground).child(
            "Point Scroll Rack at another file with --user-db <path> or SCROLLRACK_USER_DB.",
        ))
        .children(updates_help(cx))
}

/// The way to a newer version, on the screens that this one can't get past: it
/// may be what's wrong. Nothing is checked on its own there, as the setting for
/// that is out of reach.
fn updates_help(cx: &App) -> Option<impl IntoElement> {
    let button = updates::button("check-for-updates", cx)?;
    let status = Updates::global(cx)?.read(cx).status();
    Some(
        v_flex()
            .pt_3()
            .gap_2()
            .items_center()
            .child(button)
            .children(status.map(|status| {
                div().max_w(px(560.)).child(
                    Label::new(status)
                        .text_sm()
                        .text_center()
                        .text_color(cx.theme().muted_foreground),
                )
            })),
    )
}

/// The start screen while there's no catalog, with the button to get one.
fn no_catalog(error: &OpenError, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let shown = |path: &Path| {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        path.display().to_string()
    };
    let other = "To use another catalog, open Scroll Rack with --db <path> or SCROLLRACK_DB.";
    let (title, detail, action, hint) = match error {
        OpenError::Missing(path) | OpenError::Empty(path) => (
            "Get the cards to start",
            "Scroll Rack keeps every card on this computer, so searching is quick and works \
             offline."
                .to_string(),
            Some("Download card data"),
            format!("They'll be kept in {}. {other}", shown(path)),
        ),
        OpenError::Outdated(path) => (
            "The card data needs an update",
            "This version of Scroll Rack keeps more about the cards. Your decks and collection \
             stay as they are."
                .to_string(),
            Some("Update card data"),
            format!("It's kept in {}. {other}", shown(path)),
        ),
        OpenError::Failed(path, e) => (
            "Couldn't open the card catalog",
            format!("{}: {e}", shown(path)),
            None,
            other.to_string(),
        ),
    };
    let data = CardData::global(cx);
    let stuck = matches!(error, OpenError::Failed(..))
        || (data.as_ref()).is_some_and(|data| data.read(cx).note(Part::Cards).is_some());
    let message = v_flex()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_3()
        .px_4()
        .child(
            Label::new(title)
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(
            div().max_w(px(560.)).child(
                Label::new(detail)
                    .text_center()
                    .text_color(theme.muted_foreground),
            ),
        )
        .when_some(action.zip(data), |this, (action, data)| {
            this.child(download_card_data(action, data, cx))
        })
        .child(
            div().max_w(px(560.)).child(
                Label::new(hint)
                    .text_xs()
                    .text_center()
                    .text_color(theme.muted_foreground),
            ),
        )
        .when(stuck, |this| this.children(updates_help(cx)));
    v_flex()
        .size_full()
        .bg(theme.background)
        .child(title_bar(None, None, Vec::new(), cx))
        .child(message)
}

/// The button that gets the card data, or how far that is.
fn download_card_data(action: &'static str, data: Entity<CardData>, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let now = data.read(cx);
    let error = now.note(Part::Cards).cloned();
    // As high with the button as with the progress, so nothing jumps.
    let area = v_flex()
        .w(px(320.))
        .h(px(72.))
        .items_center()
        .justify_center()
        .gap_2();
    let area = match now.stage() {
        Some(stage) => {
            let (text, percent) = match stage {
                Stage::Downloading(bytes) => match bytes.total.filter(|total| *total > 0) {
                    Some(total) => (
                        format!(
                            "Downloading… {:.0} of {}",
                            bytes.done as f64 / 1e6,
                            ui::bytes(total)
                        ),
                        Some(bytes.done as f32 / total as f32 * 100.),
                    ),
                    None => ("Downloading…".to_string(), None),
                },
                Stage::Importing => ("Adding the cards…".to_string(), None),
            };
            area.child(
                Progress::new("download-progress")
                    .value(percent.unwrap_or(0.))
                    .loading(percent.is_none())
                    .accessibility_label("Card data"),
            )
            .child(
                Label::new(text)
                    .text_sm()
                    .text_color(theme.muted_foreground),
            )
        }
        None => area
            .child(
                Button::new("download-cards")
                    .primary()
                    .label(match error {
                        Some(_) => "Try again",
                        None => action,
                    })
                    .on_click(move |_, _, cx| {
                        data.update(cx, |data, cx| data.update_now(Part::Cards, cx))
                    }),
            )
            .child(
                Label::new("60 MB to download, about 400 MB on disk.")
                    .text_sm()
                    .text_color(theme.muted_foreground),
            ),
    };
    v_flex()
        .items_center()
        .gap_2()
        .child(area)
        .children(error.map(|error| {
            div().max_w(px(560.)).child(
                Label::new(error)
                    .text_sm()
                    .text_center()
                    .text_color(theme.danger),
            )
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cards_next_to_one() {
        let list = |ids: &str| -> Vec<Listed> {
            ids.chars().map(|id| Listed::new(id.to_string())).collect()
        };
        let next_to = |ids: &str, card: &str, at| neighbors(&list(ids), &list(card)[0], at);
        assert_eq!(next_to("abc", "b", Some(1)), (Some(0), Some(2)));
        assert_eq!(next_to("abc", "a", None), (None, Some(1)));
        assert_eq!(next_to("abc", "c", None), (Some(1), None));
        // The one at hand, when it's listed more than once; the same card
        // isn't a step.
        assert_eq!(next_to("abacc", "a", Some(2)), (Some(1), Some(3)));
        assert_eq!(next_to("abbbc", "b", Some(1)), (Some(0), Some(4)));
        // Gone from the middle, from the end, and with the rest.
        assert_eq!(next_to("ac", "b", Some(1)), (Some(0), Some(1)));
        assert_eq!(next_to("ab", "c", Some(2)), (Some(1), None));
        assert_eq!(next_to("a", "c", Some(4)), (Some(0), None));
        assert_eq!(next_to("", "a", Some(0)), (None, None));
        // Never listed.
        assert_eq!(next_to("abc", "x", None), (None, None));
    }
}

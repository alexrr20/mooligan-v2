//! Public decks, from the Decks tab: those that people with an account let
//! everyone see, the user's own among them. The server lists them, a page at a
//! time, and nothing is kept.

use std::collections::HashMap;
use std::time::Duration;

use gpui_kit::component::button::Button;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, TestSupportExt as _, Window, div, px,
};
use scrollrack_core::art::Art;
use scrollrack_core::sync::protocol::{
    DeckStats, ErrorCode, MAX_DECK_SEARCH, PublicDeckSort, PublicDeckSummary, PublicDecksRequest,
};

use crate::deck_editor::Preview;
use crate::deck_stats;
use crate::decks_view::{ART_ASPECT, columns, cover, grid};
use crate::friends::Friends;
use crate::friends_view::lost;
use crate::image_cache::{ImageStore, LruImageCache};
use crate::ui;
use crate::user_data::UserData;

/// After typing in the search box.
const DEBOUNCE: Duration = Duration::from_millis(300);
const SEARCH_WIDTH: f32 = 240.;

const SORTS: [(&str, PublicDeckSort); 3] = [
    ("Newest", PublicDeckSort::Newest),
    ("Most liked", PublicDeckSort::Likes),
    ("Most viewed", PublicDeckSort::Views),
];
/// Whose decks: everyone's, or only friends'.
const WHOSE: [&str; 2] = ["Everyone", "Friends"];

pub enum PublicEvent {
    Back,
    /// Show one of the user's own decks.
    Open(String),
    /// Show someone else's.
    Preview(Preview),
}

struct Tile {
    deck: PublicDeckSummary,
    /// The URL of its art, if the catalog has the card.
    art: Option<String>,
}

enum State {
    Loading,
    Loaded(Vec<Tile>),
    Failed(SharedString),
}

/// What the decks listed go by besides the toolbar: who's asking, whom they
/// blocked, and their friends.
#[derive(Default, PartialEq)]
struct Circle {
    me: Option<String>,
    blocked: Vec<String>,
    friends: Vec<String>,
}

impl Circle {
    fn of(friends: &Friends) -> Self {
        let snapshot = friends.snapshot();
        Circle {
            me: friends.me().map(str::to_string),
            blocked: (snapshot.iter().flat_map(|s| &s.blocked))
                .map(|p| p.id.clone())
                .collect(),
            friends: (snapshot.iter().flat_map(|s| &s.friends))
                .map(|p| p.id.clone())
                .collect(),
        }
    }
}

pub struct PublicDecksView {
    user: UserData,
    friends: Entity<Friends>,
    circle: Circle,
    /// Of [`SORTS`].
    sort: usize,
    friends_only: bool,
    search: Entity<InputState>,
    /// What was last looked for.
    searched: String,
    state: State,
    /// There are decks after those listed.
    more: bool,
    /// Why there aren't any more of them yet.
    more_failed: Option<SharedString>,
    debounce: Option<Task<()>>,
    load: Option<Task<()>>,
    load_more: Option<Task<()>>,
    /// The deck being fetched to show it, by its tile's id.
    opening: Option<(SharedString, Task<()>)>,
    width: Pixels,
    images: Entity<ImageStore>,
    decoded: Entity<LruImageCache>,
}

impl EventEmitter<PublicEvent> for PublicDecksView {}

impl PublicDecksView {
    pub fn new(
        user: UserData,
        friends: Entity<Friends>,
        decoded: Entity<LruImageCache>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let images = ImageStore::global(cx);
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        cx.observe(&friends, |this, friends, cx| {
            let circle = Circle::of(friends.read(cx));
            if circle != this.circle {
                let signed_out = circle.me != this.circle.me;
                this.circle = circle;
                if signed_out {
                    this.state = State::Loading;
                    this.opening = None;
                }
                this.reload(cx);
            }
        })
        .detach();
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search by deck or username"));
        cx.subscribe(&search, |this, _, event, cx| match event {
            InputEvent::Change => {
                this.debounce = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(DEBOUNCE).await;
                    let _ = this.update(cx, |this, cx| this.look(cx));
                }));
            }
            InputEvent::PressEnter { .. } => this.look(cx),
            _ => {}
        })
        .detach();
        let mut this = Self {
            user,
            circle: Circle::of(friends.read(cx)),
            friends,
            sort: 0,
            friends_only: false,
            search,
            searched: String::new(),
            state: State::Loading,
            more: false,
            more_failed: None,
            debounce: None,
            load: None,
            load_more: None,
            opening: None,
            width: px(0.),
            images,
            decoded,
        };
        this.reload(cx);
        this
    }

    /// The width the page gets, which decides its columns.
    pub fn set_width(&mut self, width: Pixels) {
        self.width = width;
    }

    /// What was seen of a deck on its own page is more recent than what's here.
    pub fn set_stats(&mut self, owner: &str, deck: &str, stats: DeckStats, cx: &mut Context<Self>) {
        if let State::Loaded(tiles) = &mut self.state
            && let Some(tile) =
                (tiles.iter_mut()).find(|t| t.deck.owner.id == owner && t.deck.id == deck)
        {
            tile.deck.stats = stats;
            cx.notify();
        }
    }

    /// Look for what's typed, if that changed.
    fn look(&mut self, cx: &mut Context<Self>) {
        self.debounce = None;
        let typed = self.search.read(cx).value().trim().to_string();
        if typed != self.searched {
            self.searched = typed;
            self.reload(cx);
        }
    }

    /// Fetch the first decks. Those from before stay until these are there.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load_more = None;
        self.more_failed = None;
        let fetch = self.fetch(0, cx);
        self.load = Some(cx.spawn(async move |this, cx| {
            let result = fetch.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok((tiles, more)) => {
                        this.state = State::Loaded(tiles);
                        this.more = more;
                    }
                    Err(e) => this.state = State::Failed(e),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn show_more(&mut self, cx: &mut Context<Self>) {
        let State::Loaded(tiles) = &self.state else {
            return;
        };
        if self.load_more.is_some() {
            return;
        }
        self.more_failed = None;
        let fetch = self.fetch(tiles.len(), cx);
        self.load_more = Some(cx.spawn(async move |this, cx| {
            let result = fetch.await;
            let _ = this.update(cx, |this, cx| {
                this.load_more = None;
                let State::Loaded(tiles) = &mut this.state else {
                    return;
                };
                match result {
                    Ok((next, more)) => {
                        // One that was published meanwhile moves the others
                        // down.
                        for tile in next {
                            if !tiles
                                .iter()
                                .any(|t| tile_id(&t.deck) == tile_id(&tile.deck))
                            {
                                tiles.push(tile);
                            }
                        }
                        this.more = more;
                    }
                    Err(e) => this.more_failed = Some(e),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The decks after the first `offset`, and whether there are more.
    fn fetch(
        &self,
        offset: usize,
        cx: &mut Context<Self>,
    ) -> Task<Result<(Vec<Tile>, bool), SharedString>> {
        let request = PublicDecksRequest {
            sort: SORTS[self.sort].1,
            friends: self.friends_only,
            search: self.searched.chars().take(MAX_DECK_SEARCH).collect(),
            offset: u32::try_from(offset).unwrap_or(u32::MAX),
        };
        let ask = self.friends.update(cx, |friends, cx| {
            friends.ask(move |server| server.public_decks(&request), cx)
        });
        let user = self.user.clone();
        cx.background_spawn(async move {
            let page = ask.await.map_err(|e| e.message)?;
            let covers: Vec<String> = (page.decks.iter())
                .filter_map(|d| d.cover_card_id.clone())
                .collect();
            // Without their art they're still decks.
            let arts: HashMap<String, Art> = user.arts(&covers).unwrap_or_default();
            let art = |id: &String| arts.get(id).map(|art| art.url.clone());
            let tiles = (page.decks.into_iter())
                .map(|deck| Tile {
                    art: deck.cover_card_id.as_ref().and_then(art),
                    deck,
                })
                .collect();
            Ok((tiles, page.more))
        })
    }

    fn open(&mut self, deck: &PublicDeckSummary, window: &mut Window, cx: &mut Context<Self>) {
        if self.friends.read(cx).me() == Some(&deck.owner.id) {
            cx.emit(PublicEvent::Open(deck.id.clone()));
            return;
        }
        let (owner, id) = (deck.owner.id.clone(), deck.id.clone());
        let ask = self.friends.update(cx, |friends, cx| {
            friends.ask(move |server| server.public_deck(&owner, &id), cx)
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = ask.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.opening = None;
                match result {
                    Ok(deck) => cx.emit(PublicEvent::Preview(Preview::public(deck))),
                    Err(e) if lost(&e) => {}
                    Err(e) if e.code == Some(ErrorCode::NotFound) => {
                        ui::notify_error("This deck isn't public any more.", window, cx);
                        this.reload(cx);
                    }
                    Err(e) => ui::notify_error(e.message, window, cx),
                }
                cx.notify();
            });
        });
        self.opening = Some((tile_id(deck), task));
        cx.notify();
    }

    #[cfg(test)]
    pub fn names(&self) -> Vec<String> {
        match &self.state {
            State::Loaded(tiles) => tiles.iter().map(|t| t.deck.name.clone()).collect(),
            _ => panic!("no decks loaded"),
        }
    }

    #[cfg(test)]
    pub fn search_box(&self) -> Entity<InputState> {
        self.search.clone()
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .px_5()
            .pt_4()
            .pb_3()
            .gap_2()
            .items_center()
            .child(
                ui::back_button("public-back", "Back to your decks")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PublicEvent::Back))),
            )
            .child(
                Label::new("Public decks")
                    .flex_none()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .into_any_element()
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let sort = ui::segmented(
            "public-sort",
            &SORTS.map(|(label, _)| label),
            self.sort,
            move |i, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.sort = i;
                    this.reload(cx);
                });
            },
            cx,
        );
        let this = cx.entity().downgrade();
        let whose = ui::segmented(
            "public-whose",
            &WHOSE,
            usize::from(self.friends_only),
            move |i, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.friends_only = i == 1;
                    this.reload(cx);
                });
            },
            cx,
        );
        h_flex()
            .px_5()
            .pb_3()
            .gap_2()
            .flex_wrap()
            .items_center()
            .child(sort)
            .child(whose)
            .child(div().flex_1())
            .child(
                div()
                    .w(px(SEARCH_WIDTH))
                    .child(ui::text_box(&self.search).cleanable(true)),
            )
            .into_any_element()
    }

    fn render_tile(&self, tile: &Tile, width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let art = cover(
            tile.art.as_deref(),
            None,
            "",
            &self.images,
            &self.decoded,
            cx,
        );
        let deck = &tile.deck;
        let id = tile_id(deck);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let by = match self.friends.read(cx).me() == Some(&deck.owner.id) {
            true => "By you".to_string(),
            false => format!("By {}", deck.owner.username),
        };
        let cards = u32::try_from(deck.cards).unwrap_or(u32::MAX);
        let opening = self.opening.as_ref().is_some_and(|(o, _)| *o == id);
        let facts = match opening {
            true => "Opening…".to_string(),
            false => format!(
                "{} · {}",
                ui::format_name(deck.format.as_deref()),
                ui::plural(cards, "card", "cards")
            ),
        };
        let opened = deck.clone();
        v_flex()
            .id(ElementId::Name(id.clone()))
            .min_w_0()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .shadow_xs()
            .cursor_pointer()
            .hover(|s| s.border_color(muted.opacity(0.6)))
            .on_click(cx.listener(move |this, _, window, cx| this.open(&opened, window, cx)))
            .child(
                div()
                    .relative()
                    .w_full()
                    .h((width - px(2.)) * ART_ASPECT)
                    .child(art)
                    .child(deck_stats::on_art(
                        ElementId::Name(format!("{id}-stats").into()),
                        false,
                        Some(deck.stats),
                    )),
            )
            .child(
                v_flex()
                    .px_3()
                    .py_2()
                    .gap(px(2.))
                    .child(
                        Label::new(deck.name.clone())
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate(),
                    )
                    .child(Label::new(by).text_xs().text_color(muted).truncate())
                    .child(Label::new(facts).text_xs().text_color(muted).truncate()),
            )
            .test_support()
            .into_any_element()
    }

    fn render_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let tiles = match &self.state {
            State::Loading => {
                return div()
                    .p_5()
                    .child(ui::muted("Loading…", cx))
                    .into_any_element();
            }
            State::Failed(e) => {
                return message("Couldn't load the public decks", e.clone(), cx)
                    .child(
                        Button::new("public-retry")
                            .outline()
                            .small()
                            .label("Try again")
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    )
                    .into_any_element();
            }
            State::Loaded(tiles) => tiles,
        };
        if tiles.is_empty() {
            let (what, why) = match (self.searched.is_empty(), self.friends_only) {
                (false, _) => (
                    format!("No public decks for “{}”", self.searched),
                    "Search for part of a deck's name, or of who made it.",
                ),
                (true, true) => (
                    "None of your friends has a public deck".into(),
                    "Decks are private until the person who made them makes them public.",
                ),
                (true, false) => (
                    "No public decks yet".into(),
                    "Decks are private until you make them public, from the top of the deck's page.",
                ),
            };
            return message(what, why, cx).into_any_element();
        }
        let (columns, width) = columns(self.width);
        let shown: Vec<AnyElement> = (tiles.iter())
            .map(|tile| self.render_tile(tile, width, cx))
            .collect();
        div()
            .id("public-grid")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .px_5()
                    .pb_5()
                    .gap_4()
                    .child(grid(columns).children(shown))
                    .when(self.more, |page| {
                        page.child(
                            h_flex()
                                .justify_center()
                                .gap_3()
                                .children(self.more_failed.clone().map(|e| {
                                    Label::new(e)
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground)
                                }))
                                .child(
                                    ui::button("public-more")
                                        .outline()
                                        .label("Show more")
                                        .loading(self.load_more.is_some())
                                        .on_click(cx.listener(|this, _, _, cx| this.show_more(cx))),
                                ),
                        )
                    }),
            )
            .into_any_element()
    }
}

/// A deck's id is only its owner's.
fn tile_id(deck: &PublicDeckSummary) -> SharedString {
    format!("public-{}-{}", deck.owner.id, deck.id).into()
}

/// Instead of the decks.
fn message(what: impl Into<SharedString>, why: impl Into<SharedString>, cx: &App) -> gpui_kit::Div {
    v_flex()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_2()
        .pb(px(60.))
        .child(Label::new(what).text_lg().font_weight(FontWeight::SEMIBOLD))
        .child(
            Label::new(why)
                .max_w(px(460.))
                .text_center()
                .text_sm()
                .text_color(cx.theme().muted_foreground),
        )
}

impl Render for PublicDecksView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("public-decks")
            .size_full()
            .child(self.render_header(cx))
            .child(self.render_toolbar(cx))
            .child(self.render_body(cx))
    }
}

//! The Home tab: the next big sets, the latest decks, Magic news, and what's
//! going on in the collection. Everything on it opens something: a set, a
//! deck, a card, another tab, or a story on its site.
//!
//! All but the news comes from the local databases. The news is shown as last
//! fetched ([`Feed`]) and asked for again when the tab is looked at, at most
//! once an hour.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, h_flex, label::Label, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, ElementId, Entity, EventEmitter, FontWeight, InteractiveElement as _,
    IntoElement, ObjectFit, ParentElement as _, Pixels, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Subscription, Task,
    TestSupportExt as _, Window, black, div, img, linear_color_stop, linear_gradient, px, white,
};
use mooligan_core::collection::{self, Stats};
use mooligan_core::date;
use mooligan_core::decks::DeckSummary;
use mooligan_core::ids::now_ms;
use mooligan_core::model::Finish;
use mooligan_core::news::{Feed, News, OFFICIAL_URL, Story};
use mooligan_core::prices::{self, Change, Changes};
use mooligan_core::sets::{CardSet, Featured};
use mooligan_core::sync::Db as _;

use crate::account_dialog::ago;
use crate::app::Tab;
use crate::catalog::{Catalog, guard};
use crate::decks_view::{ART_ASPECT, art_key, cover, facts};
use crate::friends::Friends;
use crate::image_cache::{ImageKey, ImageSize, ImageState, ImageStore, LruImageCache};
use crate::sets_view::{SetSymbols, days_left};
use crate::ui;
use crate::user_data::{Revision, UserData, run};

/// Sets in the row at the top.
const SETS: usize = 3;
const SET_HEIGHT: f32 = 200.;
/// Stories listed, and at most how many of them from one site.
const STORIES: usize = 9;
const STORIES_PER_SOURCE: usize = 3;
/// Price changes listed, and over how long.
const CHANGES: usize = 5;
const CHANGE_DAYS: i32 = 7;

/// News older than this is asked for again.
const NEWS_AGE: i64 = 60 * 60 * 1000;
/// How long to wait after asking, whether or not it worked.
const NEWS_RETRY: i64 = 5 * 60 * 1000;

/// From this width on, the page has a second column.
const TWO_COLUMNS: f32 = 860.;
/// Below this width, there are only two sets in the row at the top.
const TWO_SETS: f32 = 720.;
/// The page doesn't get wider than this.
const MAX_WIDTH: f32 = 1240.;
const SIDE_WIDTH: f32 = 320.;
const PADDING: f32 = 20.;
const COLUMN_GAP: f32 = 32.;
const TILE_GAP: f32 = 16.;
/// The narrowest a deck tile gets.
const TILE_WIDTH: f32 = 180.;
const MAX_TILES: usize = 4;

pub enum HomeEvent {
    OpenSet(CardSet),
    OpenDeck(String),
    /// Open the card with this Scryfall id.
    OpenCard(String),
    NewDeck,
    ImportDeck,
    Show(Tab),
}

/// What comes from the user's own data.
struct Mine {
    decks: Vec<DeckSummary>,
    stats: Stats,
    changes: Option<Changes>,
}

pub struct HomeView {
    catalog: Catalog,
    /// `None` if the user database couldn't be opened.
    user: Option<(UserData, Entity<Friends>)>,
    feed: Feed,
    /// `None` until loaded.
    sets: Option<Result<Vec<Featured>, SharedString>>,
    mine: Option<Result<Mine, SharedString>>,
    /// `None` if there never was any.
    news: Option<News>,
    /// Reading the kept news, or asking for new ones.
    news_task: Option<Task<()>>,
    /// When the sites were last asked, in Unix ms.
    asked_at: i64,
    news_failed: bool,
    revision: Revision,
    today: i32,
    width: Pixels,
    load_sets: Option<Task<()>>,
    load_mine: Option<Task<()>>,
    images: Entity<ImageStore>,
    decoded: Entity<LruImageCache>,
    symbols: SetSymbols,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<HomeEvent> for HomeView {}

impl HomeView {
    /// Loads nothing until it's shown, see [`Self::show`].
    pub fn new(
        catalog: Catalog,
        user: Option<(UserData, Entity<Friends>)>,
        feed: Feed,
        decoded: Entity<LruImageCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        let images = ImageStore::global(cx);
        let mut subscriptions = vec![
            cx.observe(&images, |_, _, cx| cx.notify()),
            cx.observe(&Revision::global(cx), |this, revision, cx| {
                let revision = *revision.read(cx);
                if revision != this.revision {
                    this.revision = revision;
                    // Unless it hasn't been shown yet. A load that's running
                    // may have read what was there before.
                    if this.load_mine.is_some() {
                        this.reload_mine(cx);
                    }
                }
            }),
        ];
        if let Some((_, friends)) = &user {
            subscriptions.push(cx.observe(friends, |_, _, cx| cx.notify()));
        }
        Self {
            catalog,
            user,
            feed,
            sets: None,
            mine: None,
            news: None,
            news_task: None,
            asked_at: 0,
            news_failed: false,
            revision: Revision::current(cx),
            today: date::today(),
            width: px(MAX_WIDTH),
            load_sets: None,
            load_mine: None,
            images,
            decoded,
            symbols: SetSymbols::new(cx),
            _subscriptions: subscriptions,
        }
    }

    /// Call when the tab is shown, or the window with it: brings the page up
    /// to date.
    pub fn show(&mut self, cx: &mut Context<Self>) {
        self.today = date::today();
        let (catalog, today) = (self.catalog.clone(), self.today);
        self.load_sets = Some(run(
            cx,
            move || catalog.featured_sets(today, SETS),
            |this, sets, cx| {
                this.sets = Some(sets.map_err(SharedString::from));
                cx.notify();
            },
        ));
        self.reload_mine(cx);
        self.check_news(cx);
        cx.notify();
    }

    fn reload_mine(&mut self, cx: &mut Context<Self>) {
        let Some((user, _)) = self.user.clone() else {
            return;
        };
        self.load_mine = Some(run(
            cx,
            move || load_mine(&user),
            |this, mine, cx| {
                this.mine = Some(mine.map_err(SharedString::from));
                cx.notify();
            },
        ));
    }

    /// Show the kept news if none is shown yet, then ask for new ones if it's
    /// time.
    fn check_news(&mut self, cx: &mut Context<Self>) {
        if self.news_task.is_some() {
            return;
        }
        let now = now_ms();
        if let Some(news) = &self.news {
            if now - news.fetched_at >= NEWS_AGE && now - self.asked_at >= NEWS_RETRY {
                self.refresh_news(cx);
            }
            return;
        }
        let feed = self.feed.clone();
        self.news_task = Some(run(
            cx,
            move || feed.cached(),
            |this, news, cx| {
                this.news_task = None;
                this.news = news;
                cx.notify();
                match &this.news {
                    Some(_) => this.check_news(cx),
                    None if now_ms() - this.asked_at >= NEWS_RETRY => this.refresh_news(cx),
                    None => {}
                }
            },
        ));
    }

    fn refresh_news(&mut self, cx: &mut Context<Self>) {
        self.asked_at = now_ms();
        let feed = self.feed.clone();
        self.news_task = Some(run(
            cx,
            move || feed.refresh().map_err(|e| eprintln!("news: {e}")),
            |this, news, cx| {
                this.news_task = None;
                this.news_failed = news.is_err();
                if let Ok(news) = news {
                    this.news = Some(news);
                }
                cx.notify();
            },
        ));
        cx.notify();
    }

    /// The width the page gets, which decides its layout.
    pub fn set_width(&mut self, width: Pixels) {
        self.width = width;
    }

    fn render_sets(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let sets = match self.sets.as_ref()? {
            Ok(sets) if sets.is_empty() => return None,
            Ok(sets) => sets.clone(),
            Err(e) => return Some(muted(format!("Couldn't load the sets: {e}"), cx)),
        };
        let width = f32::from(self.width);
        // Names need the room more than the next set needs to stand out.
        let shown = if width < TWO_SETS { 2 } else { SETS };
        // They're in order of release. The latest that's out and the next ones
        // matter most, so older ones go first.
        let out = (sets.iter())
            .filter(|s| !s.set.is_upcoming(self.today))
            .count();
        let skipped = (sets.len().saturating_sub(shown)).min(out.saturating_sub(1));
        let sets = &sets[skipped..];
        // The next one, or the latest if none is announced.
        let next = (out - skipped).min(sets.len().saturating_sub(1));
        let banners: Vec<_> = (sets.iter().take(shown).enumerate())
            .map(|(i, set)| self.render_set(set, i == next && width >= TWO_COLUMNS, cx))
            .collect();
        Some(
            section(
                "New and upcoming sets",
                Some(link("home-sets", "All sets", Tab::Sets, cx)),
            )
            .child(h_flex().gap(px(TILE_GAP)).children(banners))
            .into_any_element(),
        )
    }

    fn render_set(
        &mut self,
        Featured { set, art }: &Featured,
        large: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let art = art.as_deref().and_then(|url| {
            let key = ImageKey::new(&art_key(url), 0, ImageSize::ArtCrop);
            match self.images.update(cx, |store, _| store.request(&key, url)) {
                ImageState::Ready(path) => Some(path),
                ImageState::Loading | ImageState::Unavailable => None,
            }
        });
        let symbol = self.symbols.render(set, 22., white(), cx);
        let released = set.release_day().filter(|day| *day <= self.today);
        let date = match (released, set.release_day()) {
            (Some(day), _) => format!("Out since {}", ui::date(day)),
            (None, Some(day)) => ui::date(day),
            (None, None) => "No date yet".to_string(),
        };
        let mut cards = ui::plural(set.card_count, "card", "cards");
        if released.is_none() {
            cards.push_str(" so far");
        }
        let radius = cx.theme().radius_lg;
        let open = set.clone();
        div()
            .id(ElementId::Name(format!("home-set-{}", set.code).into()))
            .relative()
            .h(px(SET_HEIGHT))
            .map(|banner| {
                if large {
                    banner.flex_grow(2.)
                } else {
                    banner.flex_grow(1.)
                }
            })
            .flex_basis(px(0.))
            .min_w_0()
            .rounded(radius)
            // Dark in both themes, as what's written on it is white.
            .bg(black().blend(white().opacity(0.18)))
            .cursor_pointer()
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(HomeEvent::OpenSet(open.clone()))))
            .children(art.map(|path| {
                img(path)
                    .image_cache(&self.decoded)
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .rounded(radius)
            }))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(radius)
                    .bg(linear_gradient(
                        180.,
                        linear_color_stop(black().opacity(0.), 0.3),
                        linear_color_stop(black().opacity(0.85), 1.),
                    ))
                    .hover(|s| s.bg(black().opacity(0.45))),
            )
            .children(days_left(set, self.today).map(|days| {
                div()
                    .absolute()
                    .top_3()
                    .left_3()
                    .px_2()
                    .py(px(2.))
                    .rounded_full()
                    .bg(black().opacity(0.6))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(white())
                    .child(days)
            }))
            .child(
                h_flex()
                    .absolute()
                    .bottom_3()
                    .left_3()
                    .right_3()
                    .gap_3()
                    .text_color(white())
                    .child(symbol)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .map(|name| {
                                        if large {
                                            name.text_xl()
                                        } else {
                                            name.text_base()
                                        }
                                    })
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(set.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(white().opacity(0.85))
                                    .child(format!("{date} · {cards}")),
                            ),
                    ),
            )
            .test_support()
            .into_any_element()
    }

    /// `width` is what the row of tiles gets.
    fn render_decks(&mut self, width: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let decks = match self.mine.as_ref()? {
            Ok(mine) => &mine.decks,
            Err(e) => return Some(muted(format!("Couldn't load your decks: {e}"), cx)),
        };
        if decks.is_empty() {
            return Some(
                section("Your decks", None)
                    .child(muted(
                        "No decks yet. Start an empty one, or paste a list from Arena, MTGO or a deck site.",
                        cx,
                    ))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(new_deck_button(cx).primary())
                            .child(
                                Button::new("home-import-deck")
                                    .outline()
                                    .small()
                                    .label("Import…")
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(HomeEvent::ImportDeck)
                                    })),
                            ),
                    )
                    .into_any_element(),
            );
        }
        let columns = tiles(width);
        let tile = (width - TILE_GAP * (columns - 1) as f32) / columns as f32;
        let all = format!("All {}", ui::plural(decks.len() as u32, "deck", "decks"));
        // The latest first.
        let shown: Vec<DeckSummary> = decks.iter().take(columns).cloned().collect();
        let theme = cx.theme();
        let (border, background, radius, muted) = (
            theme.border,
            theme.background,
            theme.radius_lg,
            theme.muted_foreground,
        );
        let tiles: Vec<AnyElement> = shown
            .iter()
            .map(|deck| {
                let id = deck.deck.id.clone();
                v_flex()
                    .id(ElementId::Name(format!("home-deck-{id}").into()))
                    .w(px(tile))
                    .flex_none()
                    .rounded(radius)
                    .border_1()
                    .border_color(border)
                    .bg(background)
                    .shadow_xs()
                    .cursor_pointer()
                    .hover(|s| s.border_color(muted.opacity(0.6)))
                    .on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(HomeEvent::OpenDeck(id.clone()))),
                    )
                    .child(div().w_full().h(px((tile - 2.) * ART_ASPECT)).child(cover(
                        deck,
                        &self.images,
                        &self.decoded,
                        cx,
                    )))
                    .child(
                        v_flex()
                            .px_3()
                            .py_2()
                            .child(
                                div()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(deck.deck.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(facts(deck)),
                            ),
                    )
                    .test_support()
                    .into_any_element()
            })
            .collect();
        let actions = h_flex()
            .gap_1()
            .child(new_deck_button(cx).ghost())
            .child(link("home-decks", all, Tab::Decks, cx));
        Some(
            section("Your decks", Some(actions.into_any_element()))
                .child(h_flex().items_start().gap(px(TILE_GAP)).children(tiles))
                .into_any_element(),
        )
    }

    fn render_news(&self, cx: &mut Context<Self>) -> AnyElement {
        let asking = self.news_task.is_some();
        let refresh = Button::new("home-refresh-news")
            .icon(IconName::RefreshCw)
            .ghost()
            .small()
            .tooltip("Check for news")
            .disabled(asking)
            .on_click(cx.listener(|this, _, _, cx| {
                if this.news_task.is_none() {
                    this.refresh_news(cx);
                }
            }));
        let status = match &self.news {
            _ if asking => Some("Checking…".to_string()),
            Some(news) if self.news_failed => Some(format!(
                "Couldn't check for news · from {}",
                ago(news.fetched_at, now_ms())
            )),
            _ => None,
        };
        let actions = h_flex()
            .gap_1()
            .children(status.map(|status| muted(status, cx)))
            .child(refresh);
        let stories = (self.news.as_ref())
            .map(|news| news.latest(STORIES, STORIES_PER_SOURCE))
            .unwrap_or_default();
        let body = if stories.is_empty() {
            if asking {
                None
            } else {
                Some(muted("Couldn't get the news. Are you online?", cx))
            }
        } else {
            Some(
                v_flex()
                    .children(
                        (stories.into_iter().enumerate())
                            .map(|(i, story)| render_story(i, story, cx)),
                    )
                    .into_any_element(),
            )
        };
        section("Latest news", Some(actions.into_any_element()))
            .children(body)
            .child(
                h_flex().child(
                    Button::new("home-official-news")
                        .ghost()
                        .small()
                        .label("Official announcements on magic.wizards.com")
                        .icon(IconName::ExternalLink)
                        .on_click(|_, _, cx| cx.open_url(OFFICIAL_URL)),
                ),
            )
            .into_any_element()
    }

    /// Friend requests waiting for an answer.
    fn render_requests(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (_, friends) = self.user.as_ref()?;
        let incoming = &friends.read(cx).snapshot()?.incoming;
        let text = match incoming.as_slice() {
            [] => return None,
            [request] => format!("{} wants to be friends", request.username),
            all => format!("{} people want to be friends", all.len()),
        };
        let theme = cx.theme();
        Some(
            h_flex()
                .id("home-friend-requests")
                .px_3()
                .py_2()
                .gap_2()
                .rounded(theme.radius_lg)
                .bg(theme.info.opacity(0.14))
                .hover(|s| s.bg(theme.info.opacity(0.22)))
                .cursor_pointer()
                .on_click(cx.listener(|_, _, _, cx| cx.emit(HomeEvent::Show(Tab::Friends))))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(text),
                )
                .child(
                    div()
                        .flex_none()
                        .text_sm()
                        .text_color(theme.info)
                        .child("Answer"),
                )
                .test_support()
                .into_any_element(),
        )
    }

    fn render_collection(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        // The decks say so if it failed.
        let stats = &self.mine.as_ref()?.as_ref().ok()?.stats;
        let body = if stats.copies == 0 {
            muted(
                "Empty so far. Add cards from their page, or import a list.",
                cx,
            )
        } else {
            let muted_foreground = cx.theme().muted_foreground;
            let figure = |value: String, label: &'static str| {
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(value),
                    )
                    .child(div().text_xs().text_color(muted_foreground).child(label))
            };
            h_flex()
                .gap_3()
                .child(figure(ui::usd(stats.value_usd), "Value"))
                .child(figure(ui::count(stats.copies), "Cards"))
                .child(figure(ui::count(stats.cards), "Unique"))
                .into_any_element()
        };
        Some(
            section(
                "Your collection",
                Some(link("home-collection", "Open", Tab::Collection, cx)),
            )
            .child(body)
            .into_any_element(),
        )
    }

    fn render_changes(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let changes = self.mine.as_ref()?.as_ref().ok()?.changes.as_ref()?;
        let days = format!("{CHANGE_DAYS} days to {}", ui::date(changes.until));
        let body = if changes.cards.is_empty() {
            muted("No big changes among your cards.", cx)
        } else {
            v_flex()
                .children(
                    (changes.cards.iter().enumerate())
                        .map(|(i, change)| render_change(i, change, cx)),
                )
                .into_any_element()
        };
        Some(
            section("Price changes", Some(muted(days, cx)))
                .child(body)
                .into_any_element(),
        )
    }
}

fn load_mine(user: &UserData) -> Result<Mine, String> {
    let decks = user.list_decks()?;
    user.with(|conn| {
        let stats = guard(|| collection::stats(conn)).map_err(|e| e.to_string())?;
        // Optional: don't lose the rest over it.
        let changes = guard(|| prices::changes(conn, CHANGE_DAYS, CHANGES))
            .inspect_err(|e| eprintln!("home: can't load price changes: {e}"))
            .unwrap_or_default();
        Ok(Mine {
            decks,
            stats,
            changes,
        })
    })
}

/// How many deck tiles fit in `width`.
fn tiles(width: f32) -> usize {
    (((width + TILE_GAP) / (TILE_WIDTH + TILE_GAP)) as usize).clamp(1, MAX_TILES)
}

fn render_story(i: usize, story: &Story, cx: &mut Context<HomeView>) -> AnyElement {
    let theme = cx.theme();
    let url = story.url.clone();
    v_flex()
        .id(("home-story", i))
        .py_2()
        .px_2()
        // The text lines up with the headings.
        .mx(px(-8.))
        .rounded(theme.radius)
        .cursor_pointer()
        .hover(|s| s.bg(theme.secondary_hover))
        .on_click(move |_, _, cx| cx.open_url(&url))
        .child(
            div()
                .truncate()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .child(story.title.clone()),
        )
        .child(
            div()
                .truncate()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(format!(
                    "{} · {}",
                    story.source,
                    ago(story.published_at, now_ms())
                )),
        )
        .test_support()
        .into_any_element()
}

fn render_change(i: usize, change: &Change, cx: &mut Context<HomeView>) -> AnyElement {
    let theme = cx.theme();
    let up = change.to >= change.from;
    let id = change.card.id.clone();
    let mut set = change.card.set_code.to_uppercase();
    match change.finish {
        Finish::Nonfoil => {}
        Finish::Foil => set.push_str(" · Foil"),
        Finish::Etched => set.push_str(" · Etched"),
    }
    h_flex()
        .id(("home-change", i))
        .py(px(6.))
        .px_2()
        .mx(px(-8.))
        .gap_3()
        .rounded(theme.radius)
        .cursor_pointer()
        .hover(|s| s.bg(theme.secondary_hover))
        .on_click(cx.listener(move |_, _, _, cx| cx.emit(HomeEvent::OpenCard(id.clone()))))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().truncate().text_sm().child(change.card.name.clone()))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(set),
                ),
        )
        .child(
            v_flex()
                .flex_none()
                .items_end()
                .child(div().text_sm().child(ui::usd(change.to)))
                .child(
                    div()
                        .text_xs()
                        .text_color(if up { theme.success } else { theme.danger })
                        .child(format!(
                            "{}{}",
                            if up { '+' } else { '−' },
                            ui::usd((change.to - change.from).abs())
                        )),
                ),
        )
        .test_support()
        .into_any_element()
}

/// A heading with something at its right end; add the content below it.
fn section(title: &'static str, end: Option<AnyElement>) -> gpui_kit::Div {
    v_flex().gap_2().child(
        h_flex()
            .h(px(28.))
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .children(end),
    )
}

/// A button to another tab.
fn link(
    id: &'static str,
    label: impl Into<SharedString>,
    tab: Tab,
    cx: &mut Context<HomeView>,
) -> AnyElement {
    Button::new(id)
        .ghost()
        .small()
        .label(label)
        .on_click(cx.listener(move |_, _, _, cx| cx.emit(HomeEvent::Show(tab))))
        .into_any_element()
}

fn new_deck_button(cx: &mut Context<HomeView>) -> Button {
    Button::new("home-new-deck")
        .small()
        .icon(IconName::Plus)
        .label("New deck")
        .on_click(cx.listener(|_, _, _, cx| cx.emit(HomeEvent::NewDeck)))
}

/// Each call must be on a line of its own: a label is identified by where it's
/// made.
#[track_caller]
fn muted(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    Label::new(text)
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .into_any_element()
}

impl Render for HomeView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = f32::from(self.width).min(MAX_WIDTH) - 2. * PADDING;
        let two_columns = f32::from(self.width) >= TWO_COLUMNS;
        let main_width = if two_columns {
            width - SIDE_WIDTH - COLUMN_GAP
        } else {
            width
        };
        let sets = self.render_sets(cx);
        let main = v_flex()
            .w(px(main_width))
            .flex_none()
            .gap_6()
            .children(self.render_decks(main_width, cx))
            .child(self.render_news(cx));
        let side: Vec<AnyElement> = [
            self.render_requests(cx),
            self.render_collection(cx),
            self.render_changes(cx),
        ]
        .into_iter()
        .flatten()
        .collect();
        let side = v_flex().gap_6().children(side);
        let columns = if two_columns {
            h_flex()
                .items_start()
                .gap(px(COLUMN_GAP))
                .child(main)
                .child(side.w(px(SIDE_WIDTH)).flex_none())
        } else {
            v_flex().gap_6().child(main).child(side)
        };
        div().id("home").size_full().overflow_y_scroll().child(
            v_flex()
                .w(px(width + 2. * PADDING))
                .mx_auto()
                .px(px(PADDING))
                .pt_4()
                .pb_6()
                .gap_6()
                .children(sets)
                .child(columns),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deck_tiles_fit() {
        assert_eq!(tiles(100.), 1);
        assert_eq!(tiles(375.), 1);
        assert_eq!(tiles(376.), 2);
        assert_eq!(tiles(5000.), MAX_TILES);
    }
}

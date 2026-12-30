//! Decks to build, from the Decks tab: Commander decks other people made, the
//! ones the user has most of the cards of first, and popular ones before others.
//! Which decks there are to compare grows with every search the user asks for,
//! until the cards have changed a lot (see [`scrollrack_core::buildable`]).

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::searchable_list::{SearchableListItem, SearchableVec};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, IndexPath, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, ElementId, Entity, EventEmitter, FontWeight,
    Global, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, Task, TestSupportExt as _, Window, div,
    px, relative,
};
use scrollrack_core::buildable::{Found, Match, Progress, Search, Site, front};
use scrollrack_core::deck_sites::Having;
use scrollrack_core::groups::{GroupSummary, Kind};
use scrollrack_core::model::text::fold;
use scrollrack_core::sync::protocol::DeckStats;

use crate::deck_editor::{Origin, Preview};
use crate::deck_stats;
use crate::decks_view::{ART_ASPECT, columns, cover, grid};
use crate::image_cache::{ImageStore, LruImageCache};
use crate::preferences::{Preferences, on_marketplace};
use crate::ui;
use crate::user_data::{Revision, UserData, run, run_in};

/// Decks on the page. Nobody scrolls past the closest ones to those they have
/// even less of.
const SHOWN: usize = 60;
const COMMANDER_WIDTH: f32 = 220.;
/// The least of a deck to have for it to be shown, in percent.
const AT_LEAST: [(&str, u32); 4] = [("All", 0), ("50%", 50), ("75%", 75), ("90%", 90)];

/// Where decks to build come from. Without one there's no looking for them.
#[derive(Clone)]
pub struct DeckSource {
    pub site: Arc<dyn Site + Send + Sync>,
    /// The file for [`scrollrack_core::buildable::Store`].
    pub store: PathBuf,
}

impl Global for DeckSource {}

pub enum BuildableEvent {
    Back,
    /// Show a deck that was found.
    Preview(Preview),
}

/// The user's side: what there is to build with.
pub struct Cards {
    pub groups: Vec<GroupSummary>,
    /// Of what's in the group, or the collection: their full names.
    pub commanders: Vec<String>,
    pub empty: bool,
}

/// Whose decks to show: those led by a card, by its full name, or all.
#[derive(Clone)]
struct Leader(Option<String>);

impl SearchableListItem for Leader {
    type Value = Option<String>;

    fn title(&self) -> SharedString {
        match &self.0 {
            Some(name) => front(name).to_string().into(),
            None => "Any commander".into(),
        }
    }

    fn display_title(&self) -> Option<AnyElement> {
        Some(Label::new(self.title()).truncate().into_any_element())
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        Label::new(self.title()).truncate()
    }

    fn value(&self) -> &Option<String> {
        &self.0
    }

    fn matches(&self, query: &str) -> bool {
        let name = self.0.as_deref().unwrap_or("Any commander");
        fold(name).contains(&fold(query))
    }
}

/// The first is for any, the others are by name.
fn leaders(commanders: &[String]) -> SearchableVec<Leader> {
    let names = commanders.iter().cloned().map(Some);
    let all: Vec<Leader> = std::iter::once(None).chain(names).map(Leader).collect();
    all.into()
}

enum State<T> {
    Loading,
    Loaded(T),
    Failed(SharedString),
}

pub struct BuildableView {
    user: UserData,
    source: DeckSource,
    cards: State<Cards>,
    decks: State<Found>,
    /// Build from this group; from the whole collection without one.
    group: Option<String>,
    /// Only decks led by this card, by its full name.
    commander: Option<String>,
    /// The menu to pick it from.
    leaders: Entity<SelectState<SearchableVec<Leader>>>,
    /// Of [`AT_LEAST`].
    at_least: usize,
    /// How far the search is, while there's one.
    progress: Option<Progress>,
    /// How the last one ended.
    ended: Option<SharedString>,
    /// Of the collection and the catalog.
    revision: (u64, u64),
    width: Pixels,
    images: Entity<ImageStore>,
    decoded: Entity<LruImageCache>,
    load_cards: Option<Task<()>>,
    load_decks: Option<Task<()>>,
    /// The request being made.
    search: Option<Task<()>>,
}

impl EventEmitter<BuildableEvent> for BuildableView {}

impl BuildableView {
    pub fn new(
        user: UserData,
        source: DeckSource,
        decoded: Entity<LruImageCache>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let images = ImageStore::global(cx);
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        cx.observe_in(
            &Revision::global(cx),
            window,
            |this, revision, window, cx| {
                let revision = revision.read(cx);
                let revision = (revision.collection, revision.catalog);
                if revision != this.revision {
                    this.revision = revision;
                    this.reload(window, cx);
                }
            },
        )
        .detach();
        let revision = Revision::current(cx);
        let leaders = cx.new(|cx| {
            let any = Some(IndexPath::default());
            SelectState::new(leaders(&[]), any, window, cx).searchable(true)
        });
        cx.subscribe(&leaders, |this, _, event, cx| {
            let SelectEvent::Confirm(picked) = event;
            this.led_by(picked.clone().flatten(), cx);
        })
        .detach();
        // Prices are of the store picked in the settings.
        on_marketplace(cx, |this: &mut Self, cx| this.reload_decks(cx)).detach();
        let mut this = Self {
            user,
            source,
            cards: State::Loading,
            decks: State::Loading,
            group: None,
            commander: None,
            leaders,
            at_least: 0,
            progress: None,
            ended: None,
            revision: (revision.collection, revision.catalog),
            width: px(0.),
            images,
            decoded,
            load_cards: None,
            load_decks: None,
            search: None,
        };
        this.reload(window, cx);
        this
    }

    /// The width the page gets, which decides its columns.
    pub fn set_width(&mut self, width: Pixels) {
        self.width = width;
    }

    /// After a change of the collection, or of what to build from.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (user, group) = (self.user.clone(), self.group.clone());
        self.load_cards = Some(run_in(
            window,
            cx,
            move || user.cards_to_build_with(group.as_deref()),
            |this, result, window, cx| {
                this.cards = match result {
                    Ok(Some(cards)) => {
                        this.list_commanders(&cards.commanders, window, cx);
                        State::Loaded(cards)
                    }
                    // The group was deleted.
                    Ok(None) => return this.build_from(None, window, cx),
                    Err(e) => State::Failed(e.into()),
                };
                cx.notify();
            },
        ));
        self.reload_decks(cx);
    }

    fn list_commanders(&mut self, names: &[String], window: &mut Window, cx: &mut Context<Self>) {
        // It may be gone.
        self.commander.take_if(|name| !names.contains(name));
        let picked = self.commander.clone();
        self.leaders.update(cx, |menu, cx| {
            menu.set_items(leaders(names), window, cx);
            if menu.selected_value() != Some(&picked) {
                menu.set_selected_value(&picked, window, cx);
            }
        });
    }

    fn reload_decks(&mut self, cx: &mut Context<Self>) {
        let (user, group) = (self.user.clone(), self.group.clone());
        let store = self.source.store.clone();
        let market = Preferences::current(cx).marketplace;
        self.load_decks = Some(run(
            cx,
            move || user.buildable_decks(&store, group.as_deref(), market),
            |this, result, cx| {
                this.decks = match result {
                    Ok(decks) => State::Loaded(decks),
                    Err(e) => State::Failed(e.into()),
                };
                cx.notify();
            },
        ));
    }

    fn build_from(&mut self, group: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.group = group;
        self.reload(window, cx);
        cx.notify();
    }

    fn led_by(&mut self, commander: Option<String>, cx: &mut Context<Self>) {
        self.commander = commander;
        cx.notify();
    }

    /// Look for more decks with the user's cards, or led by the picked
    /// commander.
    fn search(&mut self, cx: &mut Context<Self>) {
        let (user, source) = (self.user.clone(), self.source.clone());
        let (group, commander) = (self.group.clone(), self.commander.clone());
        self.progress = Some(Progress::default());
        self.ended = None;
        self.search = Some(run(
            cx,
            move || {
                user.search_decks(
                    source.site,
                    &source.store,
                    group.as_deref(),
                    commander.as_deref(),
                )
            },
            |this, search, cx| match search {
                Ok(search) => this.step(search, cx),
                Err(e) => this.end(e, cx),
            },
        ));
        cx.notify();
    }

    /// Make one request after another. Dropping the task ends it.
    fn step(&mut self, mut search: Search<Arc<dyn Site + Send + Sync>>, cx: &mut Context<Self>) {
        let user = self.user.clone();
        self.search = Some(run(
            cx,
            move || {
                let more = user.search_step(&mut search);
                (search, more)
            },
            |this, (search, more), cx| {
                let progress = search.progress().clone();
                let found = progress.found;
                // A list can be all it takes for them not to be outdated.
                let changed = |p: &Progress| (p.found, p.nth) != (found, progress.nth);
                if this.progress.as_ref().is_some_and(changed) {
                    this.reload_decks(cx);
                }
                this.progress = Some(progress);
                match more {
                    Ok(true) => this.step(search, cx),
                    Ok(false) => {
                        let ended = match found {
                            0 => "No new decks this time".into(),
                            n => format!("Found {}", ui::plural(n, "more deck", "more decks")),
                        };
                        this.end(ended, cx);
                    }
                    Err(e) => this.end(e, cx),
                }
                cx.notify();
            },
        ));
    }

    fn end(&mut self, how: String, cx: &mut Context<Self>) {
        self.search = None;
        self.progress = None;
        self.ended = Some(how.into());
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.search = None;
        self.progress = None;
        cx.notify();
    }

    /// Show the deck in the page of a deck.
    fn open(&mut self, deck: &Match, cx: &mut Context<Self>) {
        let (id, name, group) = (deck.id, deck.name.clone(), self.group.clone());
        let store = self.source.store.clone();
        let (load_store, load_name) = (store.clone(), name.clone());
        let missing_store = store.clone();
        cx.emit(BuildableEvent::Preview(Preview {
            load: Arc::new(move |user, market| {
                user.preview_buildable(&load_store, id, &load_name, market)
            }),
            missing: Arc::new(move |user, market| {
                user.missing_to_build(&missing_store, id, group.as_deref(), market)
            }),
            save: Arc::new(move |user, ()| user.save_buildable(&store, id, &name)),
            origin: Origin::Site {
                name: "Archidekt",
                url: deck.url(),
                about: about(deck),
            },
        }));
    }

    /// The decks that go by what's picked, all of them.
    fn picked<'a>(&'a self, decks: &'a [Match]) -> impl Iterator<Item = &'a Match> {
        decks.iter().filter(|d| match &self.commander {
            Some(name) => d.commanders.contains(name),
            None => true,
        })
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let status: Option<SharedString> = match &self.progress {
            Some(p) => {
                let what = match &p.having {
                    None => "Looking on Archidekt…".to_string(),
                    Some(Having::Commander(name)) => format!("Decks led by {}", front(name)),
                    Some(Having::Card(name)) => {
                        format!("Decks with {} ({} of {})", front(name), p.nth, p.all)
                    }
                };
                let found = p.having.as_ref().map(|_| format!("{} new", p.found));
                let to_read = (p.to_read > 0).then(|| format!("{} to read", p.to_read));
                let parts: Vec<String> =
                    [Some(what), found, to_read].into_iter().flatten().collect();
                Some(parts.join(" · ").into())
            }
            None => self.ended.clone(),
        };
        let ready = matches!(&self.cards, State::Loaded(cards) if !cards.empty);
        h_flex()
            .px_5()
            .pt_4()
            .pb_3()
            .gap_2()
            .items_center()
            .child(
                ui::back_button("buildable-back", "Back to your decks")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(BuildableEvent::Back))),
            )
            .child(
                Label::new("Decks you can build")
                    .flex_none()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .justify_end()
                    .children(status.map(|s| Label::new(s).text_sm().text_color(muted).truncate())),
            )
            .child(match self.progress.is_some() {
                true => ui::button("buildable-stop")
                    .outline()
                    .label("Stop")
                    .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                false => ui::button("buildable-search")
                    .primary()
                    .icon(IconName::Search)
                    .label("Search Archidekt")
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _, _, cx| this.search(cx))),
            })
            .into_any_element()
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let State::Loaded(cards) = &self.cards else {
            return div().into_any_element();
        };
        let this = cx.entity().downgrade();
        let groups: Vec<(String, String)> = (cards.groups.iter())
            .filter(|g| g.group.kind == Kind::Owned)
            .map(|g| (g.group.id.clone(), g.group.name.clone()))
            .collect();
        let from = (groups.iter())
            .find(|(id, _)| Some(id) == self.group.as_ref())
            .map_or("My collection", |(_, name)| name)
            .to_string();
        let group = self.group.clone();
        let labels = AT_LEAST.map(|(label, _)| label);
        h_flex()
            .px_5()
            .pb_3()
            .gap_2()
            .items_center()
            // With nothing to choose, it's only in the way.
            .when(!groups.is_empty(), |bar| {
                let this = this.clone();
                bar.child(
                    ui::dropdown("buildable-from")
                        .outline()
                        .label(format!("From: {from}"))
                        .dropdown_menu(move |menu, _, _| {
                            let mut menu = menu.scrollable(true).max_h(px(360.));
                            let whole = (None, "My collection".to_string());
                            let groups = groups.iter().map(|(id, n)| (Some(id.clone()), n.clone()));
                            for (id, name) in std::iter::once(whole).chain(groups) {
                                let this = this.clone();
                                let item = PopupMenuItem::new(name).checked(id == group);
                                menu = menu.item(item.on_click(move |_, window, cx| {
                                    let id = id.clone();
                                    let _ = this.update(cx, |this, cx| {
                                        this.build_from(id, window, cx);
                                    });
                                }));
                            }
                            menu
                        }),
                )
            })
            .child(
                div().flex_none().w(px(COMMANDER_WIDTH)).child(
                    Select::new(&self.leaders)
                        .id("buildable-commander")
                        .xsmall()
                        .h(ui::CONTROL_HEIGHT)
                        .menu_width(px(300.))
                        .menu_max_h(px(360.))
                        .accessibility_label("Commander")
                        .search_placeholder("Commanders you have")
                        .empty(|_, cx| {
                            div()
                                .p_3()
                                .child(ui::muted("No commander by that name", cx))
                        }),
                ),
            )
            .child(div().flex_1())
            .child(
                Label::new("Cards I have")
                    .text_xs()
                    .text_color(cx.theme().muted_foreground),
            )
            .child({
                let this = cx.entity().downgrade();
                ui::segmented(
                    "buildable-least",
                    &labels,
                    self.at_least,
                    move |i, _, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.at_least = i;
                            cx.notify();
                        });
                    },
                    cx,
                )
            })
            .into_any_element()
    }

    fn render_tile(&self, deck: &Match, width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let market = Preferences::current(cx).marketplace;
        let art = cover(
            deck.art.as_deref(),
            Some(deck.color_identity),
            "",
            &self.images,
            &self.decoded,
            cx,
        );
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let opened = deck.clone();
        v_flex()
            .id(ElementId::Name(format!("buildable-{}", deck.id).into()))
            .min_w_0()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .shadow_xs()
            .cursor_pointer()
            .hover(|s| s.border_color(muted.opacity(0.6)))
            .on_click(cx.listener(move |this, _, _, cx| this.open(&opened, cx)))
            .child(div().w_full().h((width - px(2.)) * ART_ASPECT).child(art))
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
                    .child(
                        Label::new(deck.led_by())
                            .text_xs()
                            .text_color(muted)
                            .truncate(),
                    )
                    .child(
                        h_flex()
                            .pt_1()
                            .gap_2()
                            .child(
                                Label::new(format!("{}%", deck.percent()))
                                    .flex_none()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .child(bar(deck, cx)),
                    )
                    .child(
                        Label::new(format!(
                            "{} of {} · {}",
                            deck.have,
                            ui::plural(deck.needed, "card", "cards"),
                            to_buy(deck, market.currency()),
                        ))
                        .text_xs()
                        .text_color(muted)
                        .truncate(),
                    )
                    .child(
                        Label::new(popularity(deck))
                            .text_xs()
                            .text_color(muted)
                            .truncate(),
                    ),
            )
            .test_support()
            .into_any_element()
    }

    fn render_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let (cards, decks) = match (&self.cards, &self.decks) {
            (State::Failed(e), _) | (_, State::Failed(e)) => {
                return message("Couldn't load the decks", e.clone(), cx);
            }
            (State::Loaded(cards), State::Loaded(decks)) => (cards, decks),
            _ => {
                return div()
                    .p_5()
                    .child(ui::muted("Loading…", cx))
                    .into_any_element();
            }
        };
        if cards.empty {
            let what = match self.group {
                Some(_) => "This group is empty",
                None => "Your collection is empty",
            };
            return message(what, "Add or import some cards to find decks for them.", cx);
        }
        let picked: Vec<&Match> = self.picked(&decks.decks).collect();
        // Popular decks can come before it.
        let Some(closest) = picked.iter().max_by_key(|d| d.percent()) else {
            if self.progress.is_some() {
                return message(
                    "Looking for decks…",
                    "The first ones take a few seconds.",
                    cx,
                );
            }
            if decks.outdated {
                let what = match self.group {
                    Some(_) => "This group has changed a lot since the last search",
                    None => "Your collection has changed a lot since the last search",
                };
                return message(
                    what,
                    "The decks it found were for the cards you had. Search again to find decks for \
                     the ones you have now.",
                    cx,
                );
            }
            let what = match &self.commander {
                Some(name) => format!("No decks led by {} yet", front(name)),
                None => "Which decks can you build?".into(),
            };
            return message(
                what,
                "Search Archidekt for popular Commander decks with the cards you have, to see how \
                 much of each is in your collection. Archidekt only gets the names of the few \
                 cards that are looked for.",
                cx,
            );
        };
        let (label, least) = AT_LEAST[self.at_least];
        let enough: Vec<&Match> = (picked.iter().copied())
            .filter(|d| d.percent() >= least)
            .collect();
        if enough.is_empty() {
            return message(
                format!("No decks at {label} yet"),
                format!(
                    "You have {}% of the closest one, {}. Search again to look at more decks.",
                    closest.percent(),
                    closest.name
                ),
                cx,
            );
        }
        let (columns, width) = columns(self.width);
        let tiles: Vec<AnyElement> = (enough.iter().take(SHOWN))
            .map(|d| self.render_tile(d, width, cx))
            .collect();
        let count = match enough.len() {
            n if n > SHOWN => format!("The closest {SHOWN} of {} decks", ui::count(n as u64)),
            n => ui::plural(n as u32, "deck", "decks"),
        };
        div()
            .id("buildable-grid")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .px_5()
                    .pb_5()
                    .gap_3()
                    .child(ui::muted(
                        format!(
                            "{count}, the closest first, with a head start for popular ones. \
                             Basic lands aren't counted."
                        ),
                        cx,
                    ))
                    .child(grid(columns).children(tiles)),
            )
            .into_any_element()
    }
}

/// How much of the deck there is.
fn bar(deck: &Match, cx: &App) -> Div {
    let theme = cx.theme();
    let part = |cards: u32| relative(cards as f32 / deck.needed.max(1) as f32);
    h_flex()
        .flex_1()
        .h(px(6.))
        .rounded_full()
        .overflow_hidden()
        .bg(theme.muted)
        .child(div().h_full().w(part(deck.have)).bg(theme.primary))
        .child(
            div()
                .h_full()
                .w(part(deck.elsewhere))
                .bg(theme.primary.opacity(0.35)),
        )
}

fn to_buy(deck: &Match, currency: scrollrack_core::model::Currency) -> String {
    match deck.to_buy() {
        0 => "nothing to buy".into(),
        n if n == deck.unpriced => format!("{n} to buy"),
        // Some have no price.
        n if deck.unpriced > 0 => {
            format!("{n} to buy, at least {}", ui::money(currency, deck.cost))
        }
        n => format!("{n} to buy, about {}", ui::money(currency, deck.cost)),
    }
}

/// What people on Archidekt make of it.
fn popularity(deck: &Match) -> String {
    let count = |n: i64| u64::try_from(n).unwrap_or(0);
    deck_stats::text(DeckStats {
        views: count(deck.views),
        likes: count(deck.likes),
        comments: count(deck.comments),
    })
}

/// What's known of a deck, beside it.
fn about(deck: &Match) -> Vec<SharedString> {
    let mut facts = format!(
        "You have {} of {} ({}%)",
        deck.have,
        ui::plural(deck.needed, "card", "cards"),
        deck.percent()
    );
    if deck.elsewhere > 0 {
        facts += &format!(", and {} more in your collection", deck.elsewhere);
    }
    let by = format!("By {}", deck.owner);
    [facts, by, popularity(deck)].map(SharedString::from).into()
}

/// Instead of the decks.
fn message(what: impl Into<SharedString>, why: impl Into<SharedString>, cx: &App) -> AnyElement {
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
        .into_any_element()
}

impl Render for BuildableView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page: Stateful<Div> = v_flex().id("buildable").size_full();
        page.child(self.render_header(cx))
            .child(self.render_toolbar(cx))
            .child(self.render_body(cx))
    }
}

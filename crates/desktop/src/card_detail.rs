//! An open card, in the middle of the window over the dimmed page. On the left
//! is a list of all its printings, in the middle its image, and on the
//! right what it costs and how many the user has, with buttons to add it to
//! the collection, a deck or a group. "Rules & details" puts the rest in the
//! right column's place: the rules text, the groups it's in, the friends who
//! have it, the legality, and about the printing. What edits the deck slot the
//! card was opened from is in a bar of its own below.
//!
//! Scrolling over the image goes to the next and previous card of the list it
//! was opened from, as the arrow keys do. The images move along with it
//! ([`Glide`]), and what's beside them fades out and in as the next card takes
//! over halfway. The cards before and after are loaded ahead for that.
//!
//! Everything keeps its place from card to card: the sizes only depend on the
//! window ([`Layout`]). Staples like Sol Ring have well over a hundred
//! printings, so those are a virtualized list, and only the pictures on screen
//! are downloaded.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::base::{Dialog, Presence, Transition};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex,
    label::Label, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, Animation, AnimationExt as _, AnyElement, App, AppContext as _, ClickEvent, Context,
    Div, ElementId, Entity, EventEmitter, FocusHandle, FontWeight, ImageCache as _,
    InteractiveElement as _, IntoElement, KeyBinding, MouseMoveEvent, ObjectFit,
    ParentElement as _, Pixels, Point, Render, RenderImage, Resource, Role, ScrollDelta,
    ScrollEvent, ScrollHandle, SharedString, Size, SpringConfig, SpringState, Stateful,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Task, TestSupportExt as _,
    TouchPhase, UniformListScrollHandle, Window, black, div, img, linear_color_stop,
    linear_gradient, point, px, rems, uniform_list,
};
use scrollrack_core::cards::{CardDetail, CardFace};
use scrollrack_core::collection::{CollectionEntry, Slot};
use scrollrack_core::decks::{self, DeckCard, DeckSummary};
use scrollrack_core::friends::Owner;
use scrollrack_core::groups::{GroupSummary, Kind};
use scrollrack_core::model::format::{self, Status};
use scrollrack_core::model::{Board, CardSummary, Condition, Currency, Finish};
use scrollrack_core::prices::{PricePoint, PriceSeries};

use crate::card_grid::{self, CARD_ASPECT};
use crate::catalog::{CardPage, Catalog};
use crate::categories::{self, Change, Offered};
use crate::dialogs;
use crate::foil::{FoilSource, Shine};
use crate::friends::Friends;
use crate::image_cache::{ImageKey, ImageSize, ImageState, ImageStore, LruImageCache};
use crate::mana;
use crate::preferences::{self, Preferences};
use crate::price_chart::{self, ChartBounds, PriceChart};
use crate::sets_view::SetSymbols;
use crate::ui::{self, money, section_title};
use crate::user_data::{Revision, UserData, run, write_in};

/// Between the card and the window's edges, at least.
const MARGIN: f32 = 24.;
/// What's kept free of the page on either side, to click on.
const SIDE_ROOM: f32 = 72.;
const PADDING: f32 = 20.;
/// The image's widest; it narrows to fit the window's height.
const IMAGE_WIDTH: f32 = 374.;
/// The row below the image: the arrows, and the button that turns it over.
const CONTROLS_HEIGHT: f32 = 50.;
/// The narrowest image with room for the hint beside those.
const HINT_WIDTH: f32 = 320.;
/// The right column's narrowest and widest.
const INFO_WIDTH: (f32, f32) = (310., 420.);
/// The same of the list of printings.
const PRINTINGS_WIDTH: (f32, f32) = (264., 302.);
/// Its first lines: the name, and which printing it is.
const HEADING_HEIGHT: f32 = 92.;
/// Its last, the button that switches what's between the two.
const SWITCH_HEIGHT: f32 = 43.;
/// All there is between them but the chart, which takes the rest.
const OVERVIEW_HEIGHT: f32 = 283.;
const CHART_MIN_HEIGHT: f32 = 56.;
const TITLE_HEIGHT: f32 = 28.;
/// Above and below the box that finds a printing.
const FIND_GAP: f32 = 12.;
/// A printing in the list: how low it gets, how wide its picture is, and the
/// space beside that.
const PRINTING_HEIGHT: f32 = 78.;
const PRINTING_PICTURE: f32 = 52.;
const PRINTING_PADDING: f32 = 7.;
/// Below the list: which ones show, and the buttons to those before and after.
const PAGES_HEIGHT: f32 = 40.;
/// The bar of the deck slot, and the space above it.
const SLOT_WIDTH: f32 = 500.;
const SLOT_HEIGHT: f32 = 56.;
const SLOT_GAP: f32 = 12.;
/// How much of the page is left to see behind an open card.
const DIM: f32 = 0.6;
/// How far the card rises as it appears.
const RISE: f32 = 8.;
const SET_SYMBOL_SIZE: f32 = 16.;
/// The longest name that has the mana cost beside it.
const SHORT_NAME: usize = 20;
/// How long the price chart takes to draw itself in.
const CHART_ANIMATION: Duration = Duration::from_millis(900);
/// Between an image and the next one, as they go by.
const IMAGE_GAP: f32 = 16.;
/// How far a swipe that's let go of has to be going to reach the next card, as
/// a part of the way there.
const SWIPE_PART: f32 = 0.2;
/// The same in pixels, where nothing tells when it's let go of.
const SWIPE_DISTANCE: f32 = 12.;
/// How long a pause ends such a swipe, or the glide after one that ended.
const SWIPE_PAUSE: Duration = Duration::from_millis(150);
/// In case the end of one is never heard of.
const SWIPE_LOST: Duration = Duration::from_secs(1);
/// Fingers that rested this long before letting go don't throw the card.
const SWIPE_REST: Duration = Duration::from_millis(50);
/// How far the images are as the card changes. A bit more than half, so that
/// it doesn't change back at once.
const HALFWAY: f32 = 0.52;
/// Between these, what's beside the image fades out. A look at the next card
/// leaves it as it is.
const FADES: (f32, f32) = (0.12, 0.48);
/// How high the soft edges are that images go by under.
const EDGE: f32 = 28.;
/// How many cards a wheel can be ahead of what's shown.
const MOST_AHEAD: f32 = 3.;
/// How long an image takes to get to its place.
const GLIDE: Duration = Duration::from_millis(350);

const CONTEXT: &str = "CardDetail";

gpui_kit::actions!(card_detail, [PreviousCard, NextCard]);

/// The keys that go from card to card. Escape closes the card.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", PreviousCard, Some(CONTEXT)),
        KeyBinding::new("left", PreviousCard, Some(CONTEXT)),
        KeyBinding::new("down", NextCard, Some(CONTEXT)),
        KeyBinding::new("right", NextCard, Some(CONTEXT)),
    ]);
}

pub enum DetailEvent {
    Close,
    /// To the next card listed, or back to the previous one.
    Step {
        forward: bool,
    },
    /// Another printing was picked.
    Opened(String),
}

#[derive(Clone)]
enum State {
    Loading,
    Loaded(Rc<CardPage>),
    NotFound,
    Failed(SharedString),
}

impl From<Result<Option<CardPage>, String>> for State {
    fn from(result: Result<Option<CardPage>, String>) -> State {
        match result {
            Ok(Some(page)) => State::Loaded(Rc::new(page)),
            Ok(None) => State::NotFound,
            Err(e) => State::Failed(e.into()),
        }
    }
}

/// The deck slot the card was opened from (deck editor rows).
#[derive(Clone, PartialEq)]
pub struct DeckSlot {
    pub deck_id: String,
    pub slot: decks::Slot,
}

/// A card in a list.
#[derive(Clone, PartialEq)]
pub struct Listed {
    pub card_id: String,
    /// The finish it's listed in, if the list says.
    pub finish: Option<Finish>,
    /// What it's in if it's one of the cards of a deck of the user's.
    pub slot: Option<decks::Slot>,
}

impl Listed {
    /// Just a printing.
    pub fn new(card_id: String) -> Self {
        Listed {
            card_id,
            finish: None,
            slot: None,
        }
    }

    pub fn of_slot(slot: decks::Slot) -> Self {
        Listed {
            card_id: slot.card_id.clone(),
            finish: slot.finish,
            slot: Some(slot),
        }
    }
}

/// Where the card is in the list it was opened from.
#[derive(Clone, PartialEq)]
pub struct Steps {
    /// The card before it, and the one after it.
    pub previous: Option<Listed>,
    pub next: Option<Listed>,
    /// Which one it is, from 0, and how many there are.
    pub at: usize,
    pub of: usize,
}

impl Steps {
    fn to(&self, forward: bool) -> Option<&Listed> {
        if forward { &self.next } else { &self.previous }.as_ref()
    }
}

/// A card before or after the one shown, loaded ahead.
struct Near {
    state: State,
    /// The face shown, of one that's on its way out.
    face: usize,
}

/// What moves the images.
#[derive(Clone, Copy, Default, PartialEq)]
enum Moved {
    /// The spring, to where they belong.
    #[default]
    Spring,
    /// Fingers on a trackpad. `told` is whether they're known to be on it, so
    /// that it's known when they let go.
    Fingers { told: bool },
}

/// How far the images are on their way to another card. All distances are in
/// cards: at 1 the next one is in the place of the one shown.
///
/// A trackpad moves them exactly along; let go of, or by the notches of a
/// wheel, a spring takes them on from there. The card that's nearest is the
/// one shown, so that changes on the way ([`Glide::turned`]).
#[derive(Default)]
struct Glide {
    state: SpringState,
    target: f32,
    by: Moved,
    /// How far the fingers went.
    swiped: f32,
    /// Whether they've let go, and what still comes is the system's glide.
    over: bool,
    /// When the trackpad was last heard of.
    heard: Option<Instant>,
    /// When the spring last moved it.
    at: Option<Instant>,
}

impl Glide {
    fn offset(&self) -> f32 {
        self.state.position
    }

    fn at_rest(&self) -> bool {
        self.by == Moved::Spring && self.state.position == self.target && self.target == 0.
    }

    /// Fingers were put on the trackpad: it stays where it is for them.
    fn start(&mut self, told: bool, now: Instant) {
        self.by = Moved::Fingers { told };
        self.swiped = 0.;
        self.over = false;
        self.state.velocity = 0.;
        self.heard = Some(now);
    }

    /// They moved by `by`. `held` is whether there's no card that way.
    fn swipe(&mut self, by: f32, held: bool, now: Instant) {
        let since = (self.heard).map_or(0., |at| now.duration_since(at).as_secs_f32());
        if since > 0. {
            // Smoothed: a late event shouldn't decide where it goes.
            self.state.velocity = self.state.velocity * 0.4 + by / since * 0.6;
        }
        self.swiped += by;
        // Gives way a little, to say there's nothing more.
        self.state.position += if held { by * 0.2 } else { by };
        self.heard = Some(now);
    }

    /// They let go: on to the card it was going to, or back. Only as far as
    /// what's in sight, however fast. `least` is how far is enough.
    fn release(&mut self, least: f32, now: Instant) {
        if (self.heard).is_none_or(|at| now.duration_since(at) > SWIPE_REST) {
            self.state.velocity = 0.;
        }
        let going = self.swiped + self.state.velocity * GLIDE.as_secs_f32();
        if going * self.swiped > 0. {
            let cards = (going.abs() + 1. - least).floor();
            self.target += cards.min(self.swiped.abs().ceil()) * going.signum();
        }
        self.by = Moved::Spring;
        self.at = Some(now);
    }

    /// One card on, or back.
    fn nudge(&mut self, forward: bool, now: Instant) {
        if self.by != Moved::Spring || self.state.position == self.target {
            self.at = Some(now);
        }
        self.by = Moved::Spring;
        self.target += if forward { 1. } else { -1. };
    }

    /// The next card is the one shown now, or the previous one.
    fn turned(&mut self, forward: bool) {
        let by = if forward { 1. } else { -1. };
        self.state.position -= by;
        self.target -= by;
    }

    /// Move on to where it is `now`. Whether there's more to come.
    fn advance(&mut self, reduce_motion: bool, now: Instant) -> bool {
        if self.by != Moved::Spring {
            return false;
        }
        let there = SpringState {
            position: self.target,
            velocity: 0.,
        };
        if self.state == there {
            return false;
        }
        let since = (self.at).map_or(0., |at| now.duration_since(at).as_secs_f32());
        self.at = Some(now);
        // Without a bounce: it's a page that's turned.
        let speed = std::f32::consts::TAU / GLIDE.as_secs_f32();
        let spring = SpringConfig::new(speed * speed, 2. * speed, 1.);
        self.state = spring.step(self.state, self.target, since);
        let left = (self.state.position - self.target).abs();
        if reduce_motion || left < 0.0005 && self.state.velocity.abs() < 0.05 {
            self.state = there;
        }
        self.state != there
    }
}

/// The user's data about the shown card.
#[derive(Default)]
struct Owned {
    /// The printing it was loaded for, which may be the one shown before.
    card_id: String,
    /// Every collection entry of the card (any printing).
    entries: Vec<CollectionEntry>,
    decks: Vec<DeckSummary>,
    groups: Vec<GroupSummary>,
    /// Where copies of the shown printing are: the group, and the pile's
    /// copies there.
    in_groups: Vec<(GroupSummary, Slot, u32)>,
    slot: Option<InDeck>,
}

/// The context deck.
struct InDeck {
    name: String,
    /// What's in the context slot.
    card: Option<DeckCard>,
    categories: Arc<Offered>,
}

pub struct CardDetailView {
    focus: FocusHandle,
    catalog: Catalog,
    user: Option<UserData>,
    slot: Option<DeckSlot>,
    owned: Option<Owned>,
    owned_load: Option<Task<()>>,
    revision: Revision,
    friends: Option<Entity<Friends>>,
    /// Friends who have the shown card, most copies first.
    owners: Vec<Owner>,
    owners_load: Option<Task<()>>,
    friends_revision: u64,
    /// The finish picked, which the card shown may not have: see
    /// [`Self::finish`]. Kept across cards.
    finish: Finish,
    /// `None` if it wasn't opened from a list.
    steps: Option<Steps>,
    /// The cards before and after, by id.
    near: HashMap<String, Near>,
    near_load: Option<Task<()>>,
    glide: Glide,
    /// The image of the card shown, if it's foil.
    shine: Option<Entity<Shine>>,
    /// Ends a swipe that nothing says the end of.
    swipe_end: Option<Task<()>>,
    /// The way of the step asked for as the images passed halfway.
    turning: Option<bool>,
    /// How far it is from an image to the next, as last laid out.
    travel: f32,
    /// Whether the right column has the rules and details.
    reference: bool,
    reference_scroll: ScrollHandle,
    card_id: String,
    state: State,
    /// Which face's image is shown, for cards whose faces have their own.
    face: usize,
    /// The currency picked for the chart, if not the marketplace's. Kept
    /// across cards.
    chart_currency: Option<Currency>,
    /// How far back the chart goes. Kept across cards.
    price_period: PricePeriod,
    /// The chart point under the mouse (an index into the period's points).
    price_hover: Option<usize>,
    chart_bounds: ChartBounds,
    load: Option<Task<()>>,
    /// Loading everything again.
    refresh: Option<Task<()>>,
    /// What to find in the printings.
    find: Entity<InputState>,
    /// The printings found, as indexes into the page's.
    found: Vec<usize>,
    printings_scroll: UniformListScrollHandle,
    /// How many show at once, as last laid out.
    rows: usize,
    /// Whether to scroll to the one shown.
    reveal: bool,
    symbols: SetSymbols,
    images: Entity<ImageStore>,
    decoded: Entity<LruImageCache>,
}

impl EventEmitter<DetailEvent> for CardDetailView {}

impl CardDetailView {
    pub fn new(
        catalog: Catalog,
        user: Option<UserData>,
        friends: Option<Entity<Friends>>,
        decoded: Entity<LruImageCache>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let images = ImageStore::global(cx);
        if let Some(friends) = &friends {
            cx.observe(friends, |this: &mut Self, friends, cx| {
                let revision = friends.read(cx).revision();
                if revision != this.friends_revision {
                    this.friends_revision = revision;
                    this.load_owners(cx);
                }
            })
            .detach();
        }
        let friends_revision = friends.as_ref().map_or(0, |f| f.read(cx).revision());
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        // The chart goes back to the marketplace's prices.
        preferences::on_marketplace(cx, |this: &mut Self, cx| {
            this.chart_currency = None;
            this.price_hover = None;
            cx.notify();
        })
        .detach();
        Revision::on_catalog(cx, Self::refresh).detach();
        let find = cx.new(|cx| InputState::new(window, cx).placeholder("Find set or number"));
        cx.subscribe(&find, |this: &mut Self, _, event, cx| match event {
            InputEvent::Change => {
                this.find_printings(cx);
                let nothing = this.find.read(cx).value().trim().is_empty();
                this.reveal = nothing;
                if !nothing {
                    this.scroll_printings(0, 0.);
                }
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                let first = match (&this.state, this.found.first()) {
                    (State::Loaded(page), Some(ix)) => page.printings[*ix].id.clone(),
                    _ => return,
                };
                this.pick_printing(first, cx);
            }
            _ => {}
        })
        .detach();
        if user.is_some() {
            cx.observe(&Revision::global(cx), |this: &mut Self, revision, cx| {
                let current = *revision.read(cx);
                if current != this.revision {
                    this.revision = current;
                    this.load_owned(cx);
                }
            })
            .detach();
        }
        Self {
            focus: cx.focus_handle(),
            catalog,
            user,
            slot: None,
            owned: None,
            owned_load: None,
            revision: Revision::current(cx),
            friends,
            owners: Vec::new(),
            owners_load: None,
            friends_revision,
            finish: Finish::Nonfoil,
            steps: None,
            near: HashMap::new(),
            near_load: None,
            glide: Glide::default(),
            shine: None,
            swipe_end: None,
            turning: None,
            travel: IMAGE_WIDTH * CARD_ASPECT,
            reference: false,
            reference_scroll: ScrollHandle::new(),
            card_id: String::new(),
            state: State::Loading,
            face: 0,
            chart_currency: None,
            price_period: PricePeriod::Days90,
            price_hover: None,
            chart_bounds: ChartBounds::default(),
            load: None,
            refresh: None,
            find,
            found: Vec::new(),
            printings_scroll: UniformListScrollHandle::new(),
            rows: 0,
            reveal: false,
            symbols: SetSymbols::new(cx),
            images,
            decoded,
        }
    }

    /// Show a card, opened from deck slot `slot` (or from anywhere else). If
    /// it's listed in a `finish`, that's the one picked.
    pub fn show_in(
        &mut self,
        id: &str,
        slot: Option<DeckSlot>,
        finish: Option<Finish>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // It was for the previous card.
        if !self.find.read(cx).value().is_empty() {
            (self.find).update(cx, |find, cx| find.set_value("", window, cx));
            self.find_printings(cx);
            self.reveal = true;
        }
        if slot != self.slot {
            self.slot = slot;
            self.load_owned(cx);
        }
        if let Some(finish) = finish {
            self.finish = finish;
            self.price_hover = None;
        }
        self.show(id, cx);
        match self.turning.take() {
            Some(forward) => self.glide.turned(forward),
            None => self.stop(),
        }
    }

    /// Gets the focus when the card opens, and keeps it inside.
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    /// The deck slot it's opened from, as it is now: the finish and the
    /// printing can be changed here.
    pub fn slot(&self) -> Option<&DeckSlot> {
        self.slot.as_ref()
    }

    /// The printing shown, or about to be.
    pub fn card_id(&self) -> &str {
        &self.card_id
    }

    pub fn set_steps(&mut self, steps: Option<Steps>, cx: &mut Context<Self>) {
        if steps != self.steps {
            self.steps = steps;
            // Notches of a wheel may have gone past what's now the last card.
            self.limit();
            self.load_near(cx);
            cx.notify();
        }
    }

    /// The card before or after this one, if there's one.
    fn to(&self, forward: bool) -> Option<&Listed> {
        self.steps.as_ref().and_then(|steps| steps.to(forward))
    }

    /// Show the next card at once, or the previous one.
    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.to(forward).is_some() {
            self.stop();
            cx.emit(DetailEvent::Step { forward });
        }
    }

    /// Have the images move there.
    fn glide(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.swipe_end = None;
        self.glide.nudge(forward, cx.background_executor().now());
        self.limit();
        cx.notify();
    }

    /// Move the images on. As they pass halfway, the card changes.
    fn advance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        if self.glide.advance(cx.reduce_motion(), now) {
            window.request_animation_frame();
        }
        if self.glide.at_rest() {
            // One that's gone is on its front again.
            self.near.values_mut().for_each(|near| near.face = 0);
            return;
        }
        let forward = self.glide.offset() > 0.;
        let Some(to) = self.to(forward).map(|card| card.card_id.clone()) else {
            return;
        };
        if self.turning.is_some() || self.glide.offset().abs() < HALFWAY {
            return;
        }
        if !self.near.contains_key(&to) {
            // Its place is empty until it's loaded.
            let offset = &mut self.glide.state.position;
            *offset = offset.clamp(-1., 1.);
            if self.near_load.is_none() {
                self.load_near(cx);
            }
            return;
        }
        self.turning = Some(forward);
        cx.emit(DetailEvent::Step { forward });
        // If the list has changed there may be nothing to show.
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = this.update(cx, |this, cx| {
                if this.turning.is_some() {
                    this.stop();
                    cx.notify();
                }
            });
        });
    }

    /// How much of what's beside the image shows, as another card comes by.
    fn fade(&self) -> f32 {
        let (from, to) = FADES;
        1. - ((self.glide.offset().abs() - from) / (to - from)).clamp(0., 1.)
    }

    /// Put the image back in its place at once.
    fn stop(&mut self) {
        self.glide = Glide {
            // What's left of a swipe isn't for this card.
            over: self.glide.over || self.glide.by != Moved::Spring,
            heard: self.glide.heard,
            ..Glide::default()
        };
        self.swipe_end = None;
        self.turning = None;
    }

    /// Don't go to where there are no cards.
    fn limit(&mut self) {
        let most = |forward| match self.to(forward) {
            Some(_) => MOST_AHEAD,
            None => 0.,
        };
        self.glide.target = self.glide.target.clamp(-most(false), most(true));
    }

    fn scrolled(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        if self.to(true).is_none() && self.to(false).is_none() {
            return;
        }
        let now = cx.background_executor().now();
        let by = match event.delta {
            // However far a notch goes, it's one card.
            ScrollDelta::Lines(by) => {
                if by.y != 0. && by.y.abs() >= by.x.abs() {
                    self.glide(by.y < 0., cx);
                }
                return;
            }
            // Sideways is nowhere.
            ScrollDelta::Pixels(by) if by.x.abs() > by.y.abs() => 0.,
            ScrollDelta::Pixels(by) => -f32::from(by.y) / self.travel,
        };
        let glide = &mut self.glide;
        match event.touch_phase {
            TouchPhase::Started => glide.start(true, now),
            TouchPhase::Cancelled => glide.swiped = 0.,
            _ if glide.over => {
                if (glide.heard).is_some_and(|at| now.duration_since(at) <= SWIPE_PAUSE) {
                    glide.heard = Some(now);
                    return;
                }
                glide.start(false, now);
            }
            _ if glide.by == Moved::Spring => glide.start(false, now),
            _ => {}
        }
        let held = by != 0. && {
            let past = (self.glide.offset() + by) * by > 0.;
            past && self.to(by > 0.).is_none()
        };
        self.glide.swipe(by, held, now);
        if matches!(event.touch_phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            self.let_go(cx);
        } else {
            let told = self.glide.by == Moved::Fingers { told: true };
            let pause = if told { SWIPE_LOST } else { SWIPE_PAUSE };
            let timer = cx.background_executor().timer(pause);
            self.swipe_end = Some(cx.spawn(async move |this, cx| {
                timer.await;
                let _ = this.update(cx, |this, cx| this.let_go(cx));
            }));
        }
        cx.notify();
    }

    /// The fingers left the trackpad.
    fn let_go(&mut self, cx: &mut Context<Self>) {
        self.swipe_end = None;
        let told = self.glide.by == Moved::Fingers { told: true };
        let least = match told {
            true => SWIPE_PART,
            false => SWIPE_DISTANCE / self.travel,
        };
        self.glide.release(least, cx.background_executor().now());
        self.glide.over = told;
        self.limit();
        cx.notify();
    }

    fn switch_reference(&mut self, cx: &mut Context<Self>) {
        self.reference = !self.reference;
        self.reference_scroll.set_offset(Point::default());
        self.price_hover = None;
        cx.notify();
    }

    /// Look for the printings that have every word typed in their set's name
    /// or code, or their number.
    fn find_printings(&mut self, cx: &App) {
        let State::Loaded(page) = &self.state else {
            self.found.clear();
            return;
        };
        let typed = self.find.read(cx).value().to_lowercase();
        let found = |p: &CardSummary| {
            let printing = format!("{} {} #{}", p.set_name, p.set_code, p.collector_number);
            let printing = printing.to_lowercase();
            typed.split_whitespace().all(|word| printing.contains(word))
        };
        self.found = (page.printings.iter().enumerate())
            .filter(|(_, p)| found(p))
            .map(|(ix, _)| ix)
            .collect();
    }

    /// Show another printing in this one's place.
    fn pick_printing(&mut self, id: String, cx: &mut Context<Self>) {
        self.show(&id, cx);
        cx.emit(DetailEvent::Opened(id));
    }

    pub fn show(&mut self, id: &str, cx: &mut Context<Self>) {
        if id == self.card_id && !matches!(self.state, State::Failed(_)) {
            return;
        }
        if let State::Loaded(page) = &self.state {
            let near = Near {
                state: self.state.clone(),
                face: self.face,
            };
            self.near.insert(page.card.id.clone(), near);
        }
        self.card_id = id.to_string();
        self.face = 0;
        self.price_hover = None;
        if let Some(near) = self.near.remove(id) {
            self.load = None;
            self.face = near.face;
            return self.loaded(near.state, cx);
        }
        // Keep showing the previous card until the new one arrives (no flash),
        // unless there is nothing useful on screen.
        if !matches!(self.state, State::Loaded(_)) {
            self.state = State::Loading;
        }
        let catalog = self.catalog.clone();
        let task_id = id.to_string();
        let work = cx.background_spawn(async move { catalog.card_page(&task_id) });
        self.load = Some(cx.spawn(async move |this, cx| {
            let state = State::from(work.await);
            let _ = this.update(cx, |this, cx| {
                this.loaded(state, cx);
                this.load_near(cx);
            });
        }));
        cx.notify();
    }

    /// Load the cards again from a newer catalog, each in its place.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let mut ids: Vec<String> = self.near.keys().cloned().collect();
        ids.push(self.card_id.clone());
        let catalog = self.catalog.clone();
        self.refresh = Some(run(
            cx,
            move || {
                (ids.into_iter())
                    .filter_map(|id| Some((catalog.card_page(&id).ok()?, id)))
                    .collect::<Vec<_>>()
            },
            |this, pages, cx| {
                // Another one may be shown by now.
                for (page, id) in pages {
                    let state = State::from(Ok(page));
                    if id == this.card_id {
                        this.price_hover = None;
                        this.loaded(state, cx);
                    } else if let Some(near) = this.near.get_mut(&id) {
                        near.state = state;
                    }
                }
                cx.notify();
            },
        ));
    }

    /// The card to show is there.
    fn loaded(&mut self, state: State, cx: &mut Context<Self>) {
        let before = std::mem::replace(&mut self.state, state);
        // Those of the previous card.
        self.owners.clear();
        // Another printing of the card leaves the list where it is, to look at
        // one after the other.
        let same = match (&before, &self.state) {
            (State::Loaded(before), State::Loaded(page)) => same_printings(before, page),
            _ => false,
        };
        if !same {
            self.reveal = true;
            self.reference_scroll.set_offset(Point::default());
        }
        self.find_printings(cx);
        self.load_owned(cx);
        self.load_owners(cx);
        cx.notify();
    }

    /// Load the cards before and after, once the one shown is there.
    fn load_near(&mut self, cx: &mut Context<Self>) {
        let here = match &self.state {
            State::Loaded(page) => page.card.id == self.card_id,
            State::Loading => false,
            State::NotFound | State::Failed(_) => true,
        };
        let Some(steps) = self.steps.as_ref().filter(|_| here) else {
            return;
        };
        let cards = [&steps.next, &steps.previous].into_iter().flatten();
        let ids: Vec<String> = cards.map(|card| card.card_id.clone()).collect();
        self.near.retain(|id, _| ids.contains(id));
        let missing: Vec<String> = (ids.into_iter())
            .filter(|id| !self.near.contains_key(id))
            .collect();
        if missing.is_empty() {
            self.near_load = None;
            return;
        }
        let catalog = self.catalog.clone();
        self.near_load = Some(cx.spawn(async move |this, cx| {
            for id in missing {
                let (catalog, asked) = (catalog.clone(), id.clone());
                let work = cx.background_spawn(async move { catalog.card_page(&asked) });
                let state = State::from(work.await);
                let _ = this.update(cx, |this, cx| {
                    this.near.insert(id, Near { state, face: 0 });
                    cx.notify();
                });
            }
        }));
    }

    /// Friends' usernames and copies of the shown card, as listed.
    #[cfg(test)]
    pub fn owners(&self) -> Vec<(String, u32)> {
        (self.owners.iter())
            .map(|o| (o.username.clone(), o.copies))
            .collect()
    }

    /// The card shown, which may still be the one before.
    #[cfg(test)]
    pub fn shown(&self) -> Option<&str> {
        match &self.state {
            State::Loaded(page) => Some(&page.card.id),
            _ => None,
        }
    }

    /// How far the image is on its way to the next card.
    #[cfg(test)]
    pub fn glided(&self) -> f32 {
        self.glide.offset()
    }

    /// Load which friends have the shown card. None while signed out.
    fn load_owners(&mut self, cx: &mut Context<Self>) {
        let signed_in = (self.friends.as_ref()).is_some_and(|f| f.read(cx).signed_in());
        let (Some(user), State::Loaded(page), true) = (self.user.clone(), &self.state, signed_in)
        else {
            self.owners_load = None;
            if !self.owners.is_empty() {
                self.owners.clear();
                cx.notify();
            }
            return;
        };
        let oracle_id = page
            .card
            .oracle_id
            .clone()
            .unwrap_or_else(|| page.card.id.clone());
        self.owners_load = Some(run(
            cx,
            move || user.friend_owners(&oracle_id),
            |this, result, cx| {
                this.owners = result.unwrap_or_else(|e| {
                    eprintln!("card detail: can't load friends' copies: {e}");
                    Vec::new()
                });
                cx.notify();
            },
        ));
    }

    /// Copies owned, as shown.
    #[cfg(test)]
    pub fn owned(&self) -> u32 {
        let owned = self.owned.as_ref().unwrap();
        owned.entries.iter().map(|e| e.quantity).sum()
    }

    /// Copies of the shown printing in each group.
    #[cfg(test)]
    pub fn in_groups(&self) -> Vec<(String, u32)> {
        let owned = self.owned.as_ref().unwrap();
        (owned.in_groups.iter())
            .map(|(g, _, n)| (g.group.name.clone(), *n))
            .collect()
    }

    #[cfg(test)]
    pub fn printings_scroll(&self) -> &UniformListScrollHandle {
        &self.printings_scroll
    }

    #[cfg(test)]
    pub fn reference_scroll(&self) -> &ScrollHandle {
        &self.reference_scroll
    }

    /// Load the user's copies of the shown card, the deck list, and the
    /// context slot.
    fn load_owned(&mut self, cx: &mut Context<Self>) {
        let (Some(user), State::Loaded(page)) = (self.user.clone(), &self.state) else {
            return;
        };
        let oracle_id = page
            .card
            .oracle_id
            .clone()
            .unwrap_or_else(|| page.card.id.clone());
        let card_id = page.card.id.clone();
        let slot = self.slot.clone();
        let asked = slot.clone();
        self.owned_load = Some(run(
            cx,
            move || -> Result<Owned, String> {
                let entries = user.collection_entries(&oracle_id)?;
                let decks = user.list_decks()?;
                let groups = user.groups(&[&card_id])?;
                let mut in_groups = Vec::new();
                for group in &groups.all {
                    let mut piles: Vec<(GroupSummary, Slot, u32)> = (groups.memberships.keys())
                        .map(|pile| (pile, groups.copies(&group.group.id, pile)))
                        .filter(|(_, copies)| *copies > 0)
                        .map(|(pile, copies)| (group.clone(), pile.clone(), copies))
                        .collect();
                    piles.sort_by_key(|(_, pile, _)| pile_order(pile));
                    in_groups.extend(piles);
                }
                let slot = match slot {
                    Some(context) => in_deck(&user, &context)?,
                    None => None,
                };
                Ok(Owned {
                    card_id,
                    entries,
                    decks,
                    groups: groups.all,
                    in_groups,
                    slot,
                })
            },
            move |this, result, cx| {
                match result {
                    Ok(owned) => {
                        // Not if it was changed meanwhile, to another finish.
                        if this.slot == asked
                            && let (Some(context), Some(deck)) = (&mut this.slot, &owned.slot)
                            && let Some(card) = &deck.card
                            && context.slot.card_id == card.card_id
                        {
                            // A printing that isn't made in the finish the
                            // last one had changed it.
                            if context.slot.finish != Some(card.finish) {
                                this.finish = card.finish;
                                this.price_hover = None;
                            }
                            context.slot = card.slot();
                        }
                        this.owned = Some(owned);
                    }
                    Err(e) => {
                        eprintln!("card detail: can't load user data: {e}");
                        this.owned = None;
                    }
                }
                cx.notify();
            },
        ));
    }

    /// Add `delta` near-mint copies of the shown printing to the collection.
    fn change_owned(&mut self, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(user) = self.user.clone() else {
            return;
        };
        let mut slot = Slot::new(self.card_id.clone());
        slot.finish = self.finish();
        write_in(
            window,
            cx,
            Revision::collection_changed,
            move || user.collection_add(&slot, delta),
            |_, result, window, cx| {
                if let Err(e) = result {
                    ui::notify_error(e, window, cx);
                }
            },
        );
    }

    fn deck_write(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&UserData) -> Result<String, String> + Send + 'static,
    ) {
        self.write(window, cx, Revision::decks_changed, work);
    }

    /// Run a write in the background, then show its message, if it has one.
    fn write(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        changed: fn(&mut App),
        work: impl FnOnce(&UserData) -> Result<String, String> + Send + 'static,
    ) {
        let Some(user) = self.user.clone() else {
            return;
        };
        write_in(
            window,
            cx,
            changed,
            move || work(&user),
            |_, result, window, cx| match result {
                Ok(message) if !message.is_empty() => ui::notify_success(message, window, cx),
                Ok(_) => {}
                Err(e) => ui::notify_error(e, window, cx),
            },
        );
    }

    fn add_to_deck(
        &mut self,
        deck: &DeckSummary,
        board: Board,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (deck_id, name) = (deck.deck.id.clone(), deck.deck.name.clone());
        let slot = decks::Slot {
            finish: Some(self.finish()).filter(|f| *f != Finish::Nonfoil),
            ..decks::Slot::new(board, self.card_id.clone())
        };
        let card_name = match &self.state {
            State::Loaded(page) => page.card.name.clone(),
            _ => String::new(),
        };
        self.deck_write(window, cx, move |user| {
            user.add_to_deck(&deck_id, &slot, 1)?;
            Ok(format!(
                "Added {card_name} to {name} ({})",
                board.display_name().to_lowercase()
            ))
        });
    }

    /// The pile of the shown printing, in the finish picked, that groups of
    /// owned cards take from: the near-mint one if there are several.
    fn owned_pile(&self) -> Option<Slot> {
        let State::Loaded(page) = &self.state else {
            return None;
        };
        let finish = self.finish();
        let entries = &self.owned.as_ref()?.entries;
        (entries.iter())
            .filter(|e| e.card_id == page.card.id && e.finish == finish)
            .min_by_key(|e| e.condition != Condition::NearMint)
            .map(CollectionEntry::slot)
    }

    /// The finish picked, or else one the card shown is made in.
    pub fn finish(&self) -> Finish {
        match &self.state {
            State::Loaded(page) => finish_in(page, self.finish),
            _ => self.finish,
        }
    }

    /// Add a copy of the shown printing to a group of this kind. `add` does it
    /// and gives the group's name; it gets no pile if the card isn't owned.
    fn add_to_group(
        &mut self,
        kind: Kind,
        add: impl FnOnce(&UserData, Option<&Slot>) -> Result<String, String> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let State::Loaded(page) = &self.state else {
            return;
        };
        let card_name = page.card.name.clone();
        let any = Slot {
            finish: self.finish(),
            ..Slot::new(page.card.id.clone())
        };
        let pile = match kind {
            Kind::Owned => self.owned_pile(),
            Kind::Wanted => Some(any),
        };
        self.write(window, cx, Revision::collection_changed, move |user| {
            let name = add(user, pile.as_ref())?;
            Ok(match pile {
                Some(_) => format!("Added {card_name} to {name}"),
                // Only a new group can be picked then.
                None => format!("Created {name}, without {card_name}: it isn't in your collection"),
            })
        });
    }

    fn new_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        dialogs::open_new_group(window, cx, move |name, kind, window, cx| {
            let _ = this.update(cx, |this, cx| {
                let create = move |user: &UserData, pile: Option<&Slot>| {
                    let group = match pile {
                        Some(pile) => user.create_group_with(&name, kind, pile, 1)?,
                        None => user.create_group(&name, kind)?,
                    };
                    Ok(group.name)
                };
                this.add_to_group(kind, create, window, cx)
            });
        });
    }

    fn change_group(
        &mut self,
        group: &str,
        pile: &Slot,
        delta: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (group, pile) = (group.to_string(), pile.clone());
        self.write(window, cx, Revision::collection_changed, move |user| {
            user.group_add(&group, &pile, delta)?;
            Ok(String::new())
        });
    }

    fn change_slot(&mut self, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(slot) = self.slot.clone() else {
            return;
        };
        self.deck_write(window, cx, move |user| {
            user.add_to_deck(&slot.deck_id, &slot.slot, delta)?;
            Ok(String::new())
        });
    }

    /// Turn the copies in the context slot into another finish.
    fn change_finish(
        &mut self,
        finish: Finish,
        copies: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.slot.clone() else {
            return;
        };
        if let Some(s) = &mut self.slot {
            s.slot.finish = Some(finish);
        }
        self.finish = finish;
        self.deck_write(window, cx, move |user| {
            user.set_finish(&slot.deck_id, &slot.slot, finish, copies)?;
            Ok(String::new())
        });
    }

    /// Change the categories a card has in the context deck.
    fn change_categories(
        &mut self,
        oracle_id: String,
        change: Change,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(DeckSlot { deck_id, .. }) = self.slot.clone() else {
            return;
        };
        self.deck_write(window, cx, move |user| {
            change.save(user, &deck_id, &oracle_id)?;
            Ok(String::new())
        });
    }

    /// Switch the context slot to the shown printing.
    fn use_printing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(slot) = self.slot.clone() else {
            return;
        };
        let new_id = self.card_id.clone();
        if let Some(s) = &mut self.slot {
            s.slot.card_id = new_id.clone();
        }
        self.deck_write(window, cx, move |user| {
            user.set_printing(&slot.deck_id, &slot.slot, &new_id)?;
            Ok("Printing changed".to_string())
        });
        cx.notify();
    }

    /// The name, the mana cost, and which printing it is.
    fn render_heading(&mut self, page: &CardPage, cx: &mut Context<Self>) -> AnyElement {
        let card = &page.card;
        let (ink, muted) = (cx.theme().foreground, cx.theme().muted_foreground);
        let symbol = (page.sets.get(&card.set_code))
            .map(|set| self.symbols.render(set, SET_SYMBOL_SIZE, ink, cx));
        // A card with two sides goes by the one shown, others by the first.
        let face = card.faces.get(self.face).or(card.faces.first());
        let name = face.map_or(&card.name, |face| &face.name).clone();
        let cost = [
            face.and_then(|f| f.mana_cost.as_deref()),
            card.mana_cost.as_deref(),
        ]
        .into_iter()
        .flatten()
        .find(|cost| !cost.is_empty())
        .map(|cost| mana::mana_cost(cost, cx).into_any_element());
        // Beside a long name there's no room for it.
        let (beside, below) = match name.chars().count() <= SHORT_NAME {
            true => (cost, None),
            false => (None, cost),
        };
        let printing = format!(
            "{} #{}  ·  {}",
            card.set_code.to_uppercase(),
            card.collector_number,
            title_case(&card.rarity)
        );
        let (full_name, set) = (card.name.clone(), card.set_name.clone());
        v_flex()
            .flex_none()
            .opacity(self.fade())
            .h(px(HEADING_HEIGHT))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .h(px(30.))
                    .gap_2()
                    .child(
                        div()
                            .id("card-name")
                            .min_w_0()
                            .tooltip(move |window, cx| {
                                Tooltip::new(full_name.clone()).build(window, cx)
                            })
                            .child(
                                Label::new(name)
                                    .text_xl()
                                    // Lower, it cuts the end off a "g".
                                    .line_height(px(30.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate(),
                            ),
                    )
                    .children(beside)
                    // The button that closes it is there.
                    .child(div().flex_1().min_w(px(22.))),
            )
            .child(
                h_flex()
                    .h(px(20.))
                    .mt(px(3.))
                    .gap_2()
                    .children(symbol)
                    .child(
                        div()
                            .id("card-set")
                            .min_w_0()
                            .tooltip(move |window, cx| Tooltip::new(set.clone()).build(window, cx))
                            .child(Label::new(card.set_name.clone()).text_sm().truncate()),
                    )
                    .children(card.game_changer.then(|| {
                        let (color, ink) = card_grid::game_changer_colors();
                        (card_grid::chip().bg(color))
                            .child(Label::new(card_grid::GAME_CHANGER).text_color(ink))
                    })),
            )
            .child(
                h_flex()
                    .h(px(18.))
                    .gap_2()
                    // Below the set's name.
                    .pl(px(SET_SYMBOL_SIZE + 8.))
                    .child(Label::new(printing).text_xs().text_color(muted))
                    .children(below),
            )
            .into_any_element()
    }

    fn render_close(&self, cx: &mut Context<Self>) -> Button {
        Button::new("close-detail")
            .ghost()
            .icon(IconName::Close)
            .with_size(px(28.))
            // The cross lines up with what's below it.
            .mr(px(-6.))
            .accessibility_label("Close")
            .tooltip("Close (esc)")
            .on_click(cx.listener(|_, _, _, cx| cx.emit(DetailEvent::Close)))
    }

    /// What it costs on the marketplace, and how that changed.
    fn render_price(&self, page: &CardPage, cx: &mut Context<Self>) -> AnyElement {
        let card = &page.card;
        let muted = cx.theme().muted_foreground;
        let market = Preferences::current(cx).marketplace;
        let finish = self.finish();
        let price = (card.prices.on(market, finish))
            .map_or("No price".into(), |price| money(market.currency(), price));
        let change = (page.prices.iter())
            .find(|s| s.currency == market.currency() && s.finish == finish)
            .map(|series| self.period_points(series))
            .filter(|points| points.len() > 1)
            .and_then(|points| Some((points.first()?, points.last()?)))
            .map(|(first, last)| price_change(first, last, market.currency(), cx));
        // What's only online isn't sold there.
        let name = if card.digital {
            Label::new(market.name())
                .text_xs()
                .text_color(muted)
                .into_any_element()
        } else {
            // They list a card with two sides by its front.
            let name = faces_with_images(card)
                .first()
                .map_or(&card.name, |front| &front.name);
            let url = market.search_url(name);
            let label = format!("Find on {}", market.name());
            Button::new("card-marketplace")
                .ghost()
                .xsmall()
                .h(px(20.))
                .px(px(6.))
                // The label lines up with the price.
                .ml(px(-6.))
                .text_color(muted)
                .child(Label::new(market.name()).text_xs())
                .child(Icon::new(IconName::ExternalLink).size_3())
                .accessibility_label(label.clone())
                .tooltip(label)
                .on_click(move |_, _, cx| cx.open_url(&url))
                .into_any_element()
        };
        let this = cx.entity().downgrade();
        let made_in = finishes(page);
        let labels: Vec<&str> = (made_in.iter())
            .map(|f| match f {
                Finish::Nonfoil => "Nonfoil",
                Finish::Foil => "Foil",
                Finish::Etched => "Etched",
            })
            .collect();
        let finishes = match labels[..] {
            // There's nothing to pick.
            [only] => h_flex()
                .id("card-only-finish")
                .h(ui::CONTROL_HEIGHT)
                .px(px(12.))
                .rounded(cx.theme().radius)
                .bg(cx.theme().muted)
                .child(Label::new(only).text_xs().font_weight(FontWeight::SEMIBOLD))
                .test_support()
                .into_any_element(),
            _ => ui::segmented_padded(
                "card-finish",
                &labels,
                (made_in.iter().position(|f| *f == finish)).unwrap_or(0),
                // Three only fit beside the price if they're close together.
                if labels.len() > 2 { px(6.) } else { px(12.) },
                move |i, _, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.finish = made_in[i];
                        this.price_hover = None;
                        cx.notify();
                    });
                },
                cx,
            ),
        };
        let over = format!("over {} days", self.price_period.days());
        v_flex()
            .pt_4()
            .child(
                h_flex()
                    .justify_between()
                    .items_end()
                    .child(
                        v_flex()
                            .items_start()
                            .child(h_flex().h(px(20.)).child(name))
                            .child(
                                Label::new(price)
                                    .text_2xl()
                                    .line_height(px(34.))
                                    .font_weight(FontWeight::SEMIBOLD),
                            ),
                    )
                    .child(finishes),
            )
            .child(h_flex().h(px(22.)).gap_2().children(change.map(|change| {
                h_flex()
                    .gap_2()
                    .child(change)
                    .child(Label::new(over).text_xs().text_color(muted))
            })))
            .into_any_element()
    }

    /// How many the user has, and what to add it to.
    fn render_collection(&self, card: &CardDetail, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.user.as_ref()?;
        let entries = self.entries();
        let here = |finish: Finish| -> u32 {
            (entries.iter())
                .filter(|e| e.card_id == card.id && e.finish == finish)
                .map(|e| e.quantity)
                .sum()
        };
        let total: u32 = entries.iter().map(|e| e.quantity).sum();
        let printing: Vec<String> = (Finish::ALL.into_iter())
            .map(|f| (here(f), f.display_name().to_lowercase()))
            .filter(|(copies, _)| *copies > 0)
            .map(|(copies, finish)| format!("{copies} {finish}"))
            .collect();
        let printing = match printing.is_empty() {
            true => "None of this printing".to_string(),
            false => format!("This printing: {}", printing.join(", ")),
        };
        let removable = entries.iter().any(|e| {
            e.card_id == card.id && e.finish == self.finish() && e.condition == Condition::NearMint
        });
        let theme = cx.theme();
        let counter = h_flex()
            .h(ui::CONTROL_HEIGHT)
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius)
            .child(
                ui::icon_button("owned-remove", IconName::Minus)
                    .size(px(28.))
                    .disabled(!removable)
                    .accessibility_label("Remove from collection")
                    .tooltip("Remove one near-mint copy of this printing")
                    .on_click(cx.listener(|this, _, window, cx| this.change_owned(-1, window, cx))),
            )
            .child(
                Label::new(ui::count(here(self.finish())))
                    .min_w(px(24.))
                    .text_center()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                ui::icon_button("owned-add", IconName::Plus)
                    .size(px(28.))
                    .accessibility_label("Add to collection")
                    .tooltip("Add one near-mint copy of this printing")
                    .on_click(cx.listener(|this, _, window, cx| this.change_owned(1, window, cx))),
            );
        let content = v_flex()
            .mt(px(14.))
            .pt(px(14.))
            .border_t_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        h_flex()
                            .items_baseline()
                            .gap_2()
                            .child(
                                Label::new(ui::count(total))
                                    .text_2xl()
                                    .line_height(px(30.))
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .child(Label::new("in collection").text_sm()),
                    )
                    .child(counter),
            )
            .child(
                Label::new(printing)
                    .mt(px(2.))
                    .text_xs()
                    .line_height(px(16.))
                    .text_color(theme.muted_foreground),
            )
            .child(
                h_flex()
                    .mt_3()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(self.render_add_to_deck(cx)))
                    .child(div().flex_1().min_w_0().child(self.render_add_to_group(cx))),
            );
        Some(content.into_any_element())
    }

    /// Every collection entry of the card, of any printing.
    fn entries(&self) -> &[CollectionEntry] {
        (self.owned.as_ref()).map_or(&[], |o| o.entries.as_slice())
    }

    /// The decks to add it to, and in menus of their own those for the boards
    /// other than the main one.
    fn render_add_to_deck(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let decks: Rc<[DeckSummary]> =
            (self.owned.as_ref()).map_or_else(|| [].into(), |o| o.decks.as_slice().into());
        let this = cx.entity().downgrade();
        let none = decks.is_empty();
        let add_decks = move |menu: PopupMenu, board: Board| {
            decks.iter().fold(menu, |menu, deck| {
                let label = format!(
                    "{}  ·  {}",
                    deck.deck.name,
                    ui::format_name(deck.deck.format.as_deref())
                );
                let (this, deck) = (this.clone(), deck.clone());
                menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| this.add_to_deck(&deck, board, window, cx));
                }))
            })
        };
        let icon = Icon::default().data(include_bytes!("../assets/icons/decks.svg"));
        ui::dropdown("add-to-deck")
            .outline()
            .w_full()
            .icon(icon)
            .label("Add to deck")
            .disabled(none)
            .dropdown_menu(move |menu, window, cx| {
                let menu = menu.scrollable(true).max_h(px(360.));
                let menu = add_decks(menu, Board::Main).separator();
                [Board::Sideboard, Board::Maybe, Board::Commander]
                    .into_iter()
                    .fold(menu, |menu, board| {
                        let add_decks = add_decks.clone();
                        menu.submenu(board.display_name(), window, cx, move |menu, _, _| {
                            add_decks(menu.scrollable(true).max_h(px(360.)), board)
                        })
                    })
            })
    }

    /// The bar of the deck slot the card was opened from.
    fn render_slot(&self, card: &CardDetail, cx: &mut Context<Self>) -> Option<AnyElement> {
        let DeckSlot { slot, .. } = self.slot.as_ref()?;
        let deck = self.owned.as_ref()?.slot.as_ref()?;
        let theme = cx.theme();
        let in_deck = deck.card.as_ref();
        let quantity = in_deck.map_or(0, |c| c.quantity);
        let mut place = vec![slot.board.display_name().to_string()];
        if let Some(finish) = slot.finish.filter(|f| *f != Finish::Nonfoil) {
            place.push(finish.display_name().to_string());
        }
        if let Some(card) = in_deck.filter(|c| !c.categories.is_empty()) {
            place.push(card.categories.join(", "));
        }
        // A click goes to the next finish there is.
        let finish = in_deck.and_then(|c| {
            let at = c.finishes.iter().position(|f| *f == c.finish)?;
            let next = *c.finishes.get(at + 1).or(c.finishes.first())?;
            (next != c.finish).then_some(next)
        });
        let other_printing = slot.card_id != card.id && quantity > 0;
        let strip = h_flex()
            .id("card-slot")
            .occlude()
            .w(px(SLOT_WIDTH))
            .h(px(SLOT_HEIGHT))
            .flex_none()
            .px_4()
            .gap_2()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius_lg)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        Label::new(format!("In {}: {quantity}", deck.name))
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate(),
                    )
                    .child(
                        Label::new(place.join(" · "))
                            .id("slot-place")
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .truncate(),
                    ),
            )
            .children(other_printing.then(|| {
                ui::button("use-printing")
                    .primary()
                    .label("Use this printing")
                    .tooltip(format!(
                        "Switch the deck to {} #{}",
                        card.set_code.to_uppercase(),
                        card.collector_number
                    ))
                    .on_click(cx.listener(|this, _, window, cx| this.use_printing(window, cx)))
            }))
            .children(finish.map(|finish| {
                let name = finish.display_name().to_lowercase();
                ui::button("slot-finish")
                    .outline()
                    .label(format!("Make {name}"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.change_finish(finish, quantity, window, cx)
                    }))
            }))
            .children(in_deck.map(|card| self.render_categories(card, &deck.categories, cx)))
            .child(
                Button::new("slot-remove")
                    .icon(IconName::Minus)
                    .small()
                    .outline()
                    .disabled(quantity == 0)
                    .accessibility_label("Remove one from the deck")
                    .on_click(cx.listener(|this, _, window, cx| this.change_slot(-1, window, cx))),
            )
            .child(
                Button::new("slot-add")
                    .icon(IconName::Plus)
                    .small()
                    .outline()
                    .accessibility_label("Add one to the deck")
                    .on_click(cx.listener(|this, _, window, cx| this.change_slot(1, window, cx))),
            );
        Some(strip.test_support().into_any_element())
    }

    /// The button with the categories of a card in the context deck.
    fn render_categories(
        &self,
        card: &DeckCard,
        offered: &Arc<Offered>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let this = cx.entity().downgrade();
        let (oracle_id, has) = (card.oracle_id.clone(), card.categories.clone());
        let offered = offered.clone();
        let icon = Icon::default().data(include_bytes!("../assets/icons/tag.svg"));
        Button::new("slot-categories")
            .icon(icon)
            .small()
            .outline()
            .tooltip("Categories")
            // Upwards: there's no room below the bar.
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, _, _| {
                let (this, oracle_id) = (this.clone(), oracle_id.clone());
                categories::menu(menu, &has, &offered, move |change, window, cx| {
                    let oracle_id = oracle_id.clone();
                    let _ = this.update(cx, |this, cx| {
                        this.change_categories(oracle_id, change, window, cx)
                    });
                })
            })
    }

    fn render_owners(&self, cx: &App) -> Option<AnyElement> {
        let muted = cx.theme().muted_foreground;
        let owners = self.owners.iter().map(|owner| {
            let id = &owner.friend_id;
            h_flex()
                .gap_2()
                .text_sm()
                .child(
                    Label::new(owner.username.clone())
                        .id(ElementId::Name(format!("owner-{id}").into()))
                        .flex_1()
                        .min_w_0()
                        .truncate(),
                )
                .child(
                    Label::new(ui::plural(owner.copies, "copy", "copies"))
                        .id(ElementId::Name(format!("owner-copies-{id}").into()))
                        .text_color(muted),
                )
        });
        (!self.owners.is_empty()).then(|| {
            v_flex()
                .gap_1()
                .child(
                    Label::new("Friends who have it")
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(muted),
                )
                .children(owners)
                .into_any_element()
        })
    }

    fn render_add_to_group(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let groups = (self.owned.as_ref()).map_or_else(Vec::new, |o| o.groups.clone());
        let owns_it = self.owned_pile().is_some();
        let this = cx.entity().downgrade();
        ui::dropdown("add-to-group")
            .outline()
            .w_full()
            .icon(IconName::Folder)
            .label("Add to group")
            .dropdown_menu(move |menu, _, _| {
                let new_group = {
                    let this = this.clone();
                    move |window: &mut Window, cx: &mut App| {
                        let _ = this.update(cx, |this, cx| this.new_group(window, cx));
                    }
                };
                ui::group_menu(
                    menu,
                    &groups,
                    |g| {
                        let (this, group) = (this.clone(), g.group.clone());
                        PopupMenuItem::new(g.group.name.clone())
                            .disabled(g.group.kind == Kind::Owned && !owns_it)
                            .on_click(move |_, window, cx| {
                                let (id, name) = (group.id.clone(), group.name.clone());
                                let _ = this.update(cx, |this, cx| {
                                    this.add_to_group(
                                        group.kind,
                                        move |user, pile| {
                                            if let Some(pile) = pile {
                                                user.group_add(&id, pile, 1)?;
                                            }
                                            Ok(name)
                                        },
                                        window,
                                        cx,
                                    )
                                });
                            })
                    },
                    new_group,
                )
            })
    }

    /// The groups the shown printing is in.
    fn render_groups(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        // The buttons change the printing they're for, so not the previous one's.
        let in_groups = match (&self.owned, &self.state) {
            (Some(owned), State::Loaded(page))
                if owned.card_id == page.card.id && !owned.in_groups.is_empty() =>
            {
                owned.in_groups.as_slice()
            }
            _ => return None,
        };
        let row = |(group, pile, copies): &(GroupSummary, Slot, u32)| {
            let id = &group.group.id;
            let key = format!(
                "{id}-{}-{}-{}",
                pile.finish.as_str(),
                pile.condition.as_str(),
                pile.lang.as_deref().unwrap_or_default()
            );
            let button = |name: &str, icon: IconName, delta: i32| {
                let (id, pile) = (id.clone(), pile.clone());
                ui::icon_button(ElementId::Name(format!("group-{name}-{key}").into()), icon)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.change_group(&id, &pile, delta, window, cx)
                    }))
            };
            // All there are to put in it.
            let full = group.group.kind == Kind::Owned
                && self.owned.as_ref().is_some_and(|owned| {
                    (owned.entries.iter()).any(|e| e.slot() == *pile && e.quantity <= *copies)
                });
            let finish = match pile.finish {
                Finish::Nonfoil => "",
                Finish::Foil => "Foil · ",
                Finish::Etched => "Etched · ",
            };
            let lang = match pile.lang.as_deref() {
                None | Some("en") => String::new(),
                Some(lang) => format!(" · {}", lang.to_uppercase()),
            };
            let what = format!("{finish}{}{lang}", pile.condition.label());
            h_flex()
                .gap_1()
                .items_center()
                .child(
                    Label::new(group.group.name.clone())
                        .id(ElementId::Name(format!("group-name-{key}").into()))
                        .min_w_0()
                        .text_sm()
                        .truncate(),
                )
                .child(
                    Label::new(what)
                        .id(ElementId::Name(format!("group-pile-{key}").into()))
                        .flex_1()
                        .text_xs()
                        .text_color(theme.muted_foreground),
                )
                .child(button("dec", IconName::Minus, -1))
                .child(
                    div()
                        .w(px(28.))
                        .text_center()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(copies.to_string()),
                )
                .child(button("inc", IconName::Plus, 1).disabled(full))
        };
        Some(
            v_flex()
                .gap_1()
                .child(section_title("Groups", cx))
                .children(in_groups.iter().map(row))
                .into_any_element(),
        )
    }

    /// The image of a card: which face that is, and it as decoded, if it's
    /// there. A foil shines. It's downloaded if `wanted`.
    fn image(
        &mut self,
        card: &CardDetail,
        finish: Finish,
        face: usize,
        wanted: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Picture {
        let faces = faces_with_images(card);
        let face = if faces.len() > 1 {
            face.min(faces.len() - 1)
        } else {
            0
        };
        let images = match faces.get(face) {
            Some(f) if faces.len() > 1 => best(f.image_large.as_deref(), f.image_normal.as_deref()),
            _ => best(card.images.large.as_deref(), card.images.normal.as_deref()),
        };
        let state = images.map(|(size, url)| {
            let key = ImageKey::new(&card.id, face, size);
            self.images.update(cx, |store, _| match wanted {
                true => store.request(&key, url),
                false => (store.ready(&key)).map_or(ImageState::Loading, ImageState::Ready),
            })
        });
        let foiling = card.foiling.on(finish);
        let mut decoded = |path, cx: &mut Context<Self>| {
            self.decoded.update(cx, |cache, cx| match foiling {
                Some(foiling) => cache.foiled(&(path, foiling), window, cx)?.ok(),
                None => cache.load(&Resource::Path(path), window, cx)?.ok(),
            })
        };
        let file = match &state {
            Some(ImageState::Ready(path)) => Some(path.clone()),
            _ => None,
        };
        let sharp = (file.clone()).and_then(|path| decoded(path, cx));
        let foil = file.zip(foiling).filter(|_| sharp.is_some());
        // The one of the lists, until the sharper one is there.
        let image = sharp.or_else(|| {
            let rough = ImageKey::new(&card.id, face, ImageSize::Normal);
            let rough = self.images.update(cx, |store, _| store.ready(&rough))?;
            decoded(rough, cx)
        });
        let missing = matches!(state, None | Some(ImageState::Unavailable));
        Picture {
            image,
            foil,
            missing,
        }
    }

    /// The image of the card shown, if it's foil: one that reacts to the
    /// pointer.
    fn shine(
        &mut self,
        picture: &Picture,
        radius: Pixels,
        cx: &mut Context<Self>,
    ) -> Option<Entity<Shine>> {
        let same = |shine: &Entity<Shine>| Some(shine.read(cx).source()) == picture.foil.as_ref();
        if !self.shine.as_ref().is_some_and(same) {
            let of = picture.foil.clone().zip(picture.image.clone());
            self.shine = of.map(|(source, still)| cx.new(|cx| Shine::new(source, still, cx)));
        }
        let shine = self.shine.clone()?;
        shine.update(cx, |shine, _| shine.set_radius(radius));
        Some(shine)
    }

    /// The image, and those of the cards before and after it as they go by.
    fn render_pictures(
        &mut self,
        card: &CardDetail,
        width: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let height = width * CARD_ASPECT;
        self.travel = f32::from(height) + IMAGE_GAP;
        let radius = width * 0.045;
        let offset = self.glide.offset();
        let shown = self.image(card, self.finish(), self.face, true, window, cx);
        let shine = self.shine(&shown, radius, cx);
        // Those beside it come after it, unless they're on their way.
        let wanted = shown.missing || shown.image.is_some() || offset != 0.;
        let mut pictures = vec![(0., shown)];
        for (place, forward) in [(-1., false), (1., true)] {
            let Some(card) = self.to(forward) else {
                continue;
            };
            let picked = card.finish.unwrap_or(self.finish);
            let near = (self.near.get(&card.card_id)).map(|near| (near.state.clone(), near.face));
            let picture = match near {
                Some((State::Loaded(page), face)) => {
                    let finish = finish_in(&page, picked);
                    self.image(&page.card, finish, face, wanted, window, cx)
                }
                near => Picture {
                    image: None,
                    foil: None,
                    missing: near.is_some(),
                },
            };
            pictures.push((place, picture));
        }
        let theme = cx.theme();
        let pictures = pictures.into_iter().filter_map(|(place, picture)| {
            let away: f32 = place - offset;
            // Out of sight, but decoded by now.
            if away.abs() >= 1. {
                return None;
            }
            let frame = div()
                .absolute()
                .left_0()
                .top(px(PADDING + away * self.travel))
                .w(width)
                .h(height)
                .opacity(1. - away.abs());
            let shine = shine.clone().filter(|_| place == 0.);
            Some(match picture.image {
                Some(_) if shine.is_some() => frame.children(shine),
                Some(image) => frame.child(
                    img(image)
                        .size_full()
                        .object_fit(ObjectFit::Cover)
                        // Clip the image itself: a parent's overflow_hidden
                        // clips to a rectangle, not to rounded corners.
                        .rounded(radius),
                ),
                None => frame
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(radius)
                    .bg(theme.muted)
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(match picture.missing {
                        true => "No image",
                        false => "Loading image…",
                    }),
            })
        });
        // They come up with the movement.
        let solid = theme.popover.opacity((offset.abs() * 10.).min(1.));
        let clear = theme.popover.opacity(0.);
        let edge = |top: bool| {
            let shade = linear_gradient(
                if top { 180. } else { 0. },
                linear_color_stop(solid, 0.),
                linear_color_stop(clear, 1.),
            );
            let edge = div().absolute().left_0().right_0().h(px(EDGE)).bg(shade);
            if top { edge.top_0() } else { edge.bottom_0() }
        };
        div()
            .id("card-image")
            .on_scroll(cx.listener(|this, event, _, cx| this.scrolled(event, cx)))
            .relative()
            .w(width)
            .h(height)
            .child(
                // From the panel's edge to where the controls are.
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(-PADDING))
                    .bottom_0()
                    .overflow_hidden()
                    .children(pictures)
                    .children((offset != 0.).then(|| edge(true)))
                    .children((offset != 0.).then(|| edge(false))),
            )
            .test_support()
            .into_any_element()
    }

    fn render_image(
        &mut self,
        card: &CardDetail,
        width: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let faced_images = faces_with_images(card);
        let face = self.face.min(faced_images.len().saturating_sub(1));
        let frame = self.render_pictures(card, width, window, cx);

        let steps = (self.steps.as_ref()).map(|steps| self.render_steps(steps, cx));
        let hint = (self.steps.as_ref()).is_some_and(|s| s.of > 1 && width >= px(HINT_WIDTH));
        let hint = hint.then(|| {
            h_flex()
                .gap(px(6.))
                .text_color(cx.theme().muted_foreground)
                .child(
                    Icon::default()
                        .data(include_bytes!("../assets/icons/mouse.svg"))
                        .size(px(14.)),
                )
                .child(Label::new("Scroll on card").text_xs())
        });
        let flip = (faced_images.len() > 1).then(|| {
            ui::button("flip")
                .outline()
                .icon(AssetIcon::RefreshCw)
                .label("Turn over")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.face = (face + 1) % faced_images_len(&this.state);
                    cx.notify();
                }))
        });
        v_flex()
            .flex_none()
            .pt(px(PADDING))
            .child(frame)
            .child(
                h_flex()
                    .h(px(CONTROLS_HEIGHT))
                    .justify_between()
                    .child(h_flex().children(steps))
                    .children(flip)
                    .children(hint),
            )
            .into_any_element()
    }

    /// The arrows to the previous and next card, and which one this is.
    fn render_steps(&self, steps: &Steps, cx: &mut Context<Self>) -> AnyElement {
        let step = |id: &'static str, icon, label: &'static str, key, forward, there: bool| {
            Button::new(id)
                .ghost()
                .icon(Icon::new(icon))
                .with_size(px(28.))
                .accessibility_label(label)
                .tooltip(format!("{label} ({key})"))
                .disabled(!there)
                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                    if event.is_keyboard() {
                        this.step(forward, cx);
                    } else {
                        this.glide(forward, cx);
                    }
                }))
        };
        let (up, down) = (IconName::ChevronUp, IconName::ChevronDown);
        let place = format!(
            "{} of {}",
            ui::count(steps.at as u64 + 1),
            ui::count(steps.of as u64)
        );
        h_flex()
            // The arrow lines up with the image.
            .ml(px(-6.))
            .gap_1()
            .child(step(
                "card-previous",
                up,
                "Previous card",
                "↑",
                false,
                steps.previous.is_some(),
            ))
            .child(
                Label::new(place)
                    .min_w(px(52.))
                    .text_center()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM),
            )
            .child(step(
                "card-next",
                down,
                "Next card",
                "↓",
                true,
                steps.next.is_some(),
            ))
            .into_any_element()
    }

    /// Have the list of printings start with number `first`, from 0.
    fn scroll_printings(&self, first: usize, row: f32) {
        let list = self.printings_scroll.0.borrow().base_handle.clone();
        list.set_offset(point(px(0.), px(-(first as f32 * row))));
    }

    /// The left column: the list of printings.
    fn render_printings(
        &mut self,
        page: &CardPage,
        layout: Layout,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.rows != layout.rows {
            self.rows = layout.rows;
            self.reveal = true;
        }
        let count = self.found.len();
        // The first one there can be at the top.
        let last = count.saturating_sub(layout.rows);
        if std::mem::take(&mut self.reveal) {
            // The one shown is in the middle.
            let shown = |ix: &usize| page.printings[*ix].id == page.card.id;
            let at = self.found.iter().position(shown).unwrap_or(0);
            self.scroll_printings(at.saturating_sub(layout.rows / 2).min(last), layout.row);
        }
        let top = f32::from(self.printings_scroll.0.borrow().base_handle.offset().y);
        let first = ((-top / layout.row).round().max(0.) as usize).min(last);

        let muted = cx.theme().muted_foreground;
        let list = match count {
            0 => h_flex()
                .size_full()
                .justify_center()
                .child(Label::new("No printings match").text_sm().text_color(muted))
                .into_any_element(),
            _ => uniform_list(
                "printings",
                count,
                cx.processor(move |this, rows: Range<usize>, _, cx| {
                    let State::Loaded(page) = &this.state else {
                        return Vec::new();
                    };
                    let page = page.clone();
                    rows.filter_map(|row| {
                        let p = page.printings.get(*this.found.get(row)?)?;
                        Some(this.render_printing(p, &page, layout, cx))
                    })
                    .collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.printings_scroll)
            .size_full()
            .into_any_element(),
        };

        // With all of them in sight there's nothing to say but what's found.
        let all = count <= layout.rows;
        let found = count < page.printings.len();
        let mut which = match all {
            true => ui::count(count as u64),
            false => format!(
                "{}–{} of {}",
                ui::count(first as u64 + 1),
                ui::count((first + layout.rows) as u64),
                ui::count(count as u64),
            ),
        };
        if found {
            which.push_str(" found");
        }
        let which = (found && count > 0 || !all).then_some(which);
        let turn = |id: &'static str, icon, label: &'static str, to: Option<usize>| {
            ui::icon_button(id, icon)
                .outline()
                .size(px(28.))
                .accessibility_label(label)
                .tooltip(label)
                .disabled(to.is_none())
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(to) = to {
                        this.scroll_printings(to, layout.row);
                        cx.notify();
                    }
                }))
        };
        let before = (first > 0).then(|| first.saturating_sub(layout.rows));
        let after = (first < last).then(|| (first + layout.rows).min(last));
        let pages = h_flex()
            .h(px(PAGES_HEIGHT))
            .items_end()
            .gap_1()
            .child(
                h_flex()
                    .h(px(28.))
                    .flex_1()
                    .opacity(self.fade())
                    .children(which.map(|which| Label::new(which).text_xs().text_color(muted))),
            )
            .when(!all, |s| {
                let (left, right) = (IconName::ChevronLeft, IconName::ChevronRight);
                s.child(turn("printings-before", left, "Previous printings", before))
                    .child(turn("printings-after", right, "Next printings", after))
            });

        v_flex()
            .w(px(layout.printings))
            .flex_none()
            .p(px(PADDING))
            .child(
                h_flex()
                    .h(px(TITLE_HEIGHT))
                    .items_baseline()
                    .gap_2()
                    .child(Label::new("Printings").font_weight(FontWeight::SEMIBOLD))
                    .child(
                        Label::new(ui::count(page.printings.len() as u64))
                            .opacity(self.fade())
                            .text_sm()
                            .text_color(muted),
                    ),
            )
            .child(
                div().my(px(FIND_GAP)).child(
                    ui::text_box(&self.find)
                        .prefix(Icon::new(IconName::Search).size(px(14.)).text_color(muted))
                        .cleanable(true),
                ),
            )
            .child(
                div()
                    .id("card-printings")
                    .relative()
                    .h(px(layout.rows as f32 * layout.row))
                    // The pictures line up with what's above, and there's room
                    // for the scrollbar.
                    .ml(px(-PRINTING_PADDING))
                    .mr(px(4. - PADDING))
                    .child(list)
                    .vertical_scrollbar(&self.printings_scroll)
                    // Covered, not see-through: that would show what's below
                    // the pictures.
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .bg(cx.theme().popover.opacity(1. - self.fade())),
                    )
                    .test_support(),
            )
            .child(pages)
            .into_any_element()
    }

    /// The rest of what there is to know about the card.
    fn render_reference(&self, page: &CardPage, cx: &mut Context<Self>) -> AnyElement {
        let card = &page.card;
        let mut body = v_flex().gap_5().py_4();
        if card.faces.is_empty() {
            // The heading has its mana cost.
            body = body.child(render_rules(
                None,
                None,
                card.type_line.as_deref(),
                card.oracle_text.as_deref(),
                stats(
                    card.power.as_deref(),
                    card.toughness.as_deref(),
                    card.loyalty.as_deref(),
                    card.defense.as_deref(),
                ),
                cx,
            ));
        } else {
            for face in &card.faces {
                body = body.child(render_card_face(face, cx));
            }
        }
        body.children(self.render_groups(cx))
            .children(self.render_owners(cx))
            .child(render_legalities(card, cx))
            .child(render_printing_info(card, cx))
            .into_any_element()
    }

    /// The series the chart shows for `page`: in the currency picked if this
    /// printing has it, else the marketplace's, else any, and of the finish
    /// picked if there is one.
    fn shown_series<'a>(&self, page: &'a CardPage, cx: &App) -> Option<&'a PriceSeries> {
        let market = Preferences::current(cx).marketplace.currency();
        let series = |currency: Currency| {
            let mut all = page.prices.iter().filter(move |s| s.currency == currency);
            let finish = self.finish();
            all.clone().find(|s| s.finish == finish).or(all.next())
        };
        (self.chart_currency.and_then(series))
            .or_else(|| series(market))
            .or_else(|| page.prices.first())
    }

    /// The points of `series` within the picked period, counting back from
    /// its latest day.
    fn period_points<'a>(&self, series: &'a PriceSeries) -> &'a [PricePoint] {
        let points = series.points.as_slice();
        let Some(last) = points.last() else {
            return points;
        };
        // The latest day plus the `days - 1` before it.
        let from = last.day - (self.price_period.days() - 1);
        &points[points.partition_point(|p| p.day < from)..]
    }

    fn hover_chart(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let State::Loaded(page) = &self.state else {
            return;
        };
        let hover = self
            .chart_bounds
            .get()
            .zip(self.shown_series(page, cx))
            .and_then(|(bounds, s)| {
                price_chart::nearest(self.period_points(s), bounds, event.position.x)
            });
        if hover != self.price_hover {
            self.price_hover = hover;
            cx.notify();
        }
    }

    /// The price history, with the chart `height` high.
    fn render_chart(&self, page: &CardPage, height: f32, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let series = self.shown_series(page, cx);
        let points = series.map_or(&[][..], |series| self.period_points(series));
        let (Some(series), Some(first), Some(last)) = (series, points.first(), points.last())
        else {
            // As high as with a chart.
            return h_flex()
                .h(px(82. + height))
                .justify_center()
                .child(
                    Label::new("No price history yet")
                        .text_xs()
                        .text_color(muted),
                )
                .into_any_element();
        };
        let (currency, finish) = (series.currency, series.finish);

        let mut currencies: Vec<Currency> = page.prices.iter().map(|s| s.currency).collect();
        currencies.dedup();
        let labels: Vec<&'static str> = currencies.iter().map(|c| currency_label(*c)).collect();
        let selected = currencies.iter().position(|c| *c == currency).unwrap_or(0);
        let this = cx.entity().downgrade();
        let currencies = ui::segmented_padded(
            "price-series",
            &labels,
            selected,
            px(8.),
            move |i, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.chart_currency = currencies.get(i).copied();
                    this.price_hover = None;
                    cx.notify();
                });
            },
            cx,
        );
        let this = cx.entity().downgrade();
        let period = self.price_period;
        let periods = ui::segmented_padded(
            "price-period",
            &PricePeriod::ALL.map(PricePeriod::label),
            PricePeriod::ALL
                .iter()
                .position(|p| *p == period)
                .unwrap_or(0),
            px(8.),
            move |i, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.price_period = PricePeriod::ALL[i];
                    this.price_hover = None;
                    cx.notify();
                });
            },
            cx,
        );

        // The day under the mouse, or the lowest and highest price.
        let middle = match self.price_hover.and_then(|i| points.get(i)) {
            Some(p) => Label::new(format!(
                "{} · {}",
                long_date(p.day),
                money(currency, p.price)
            ))
            .text_color(theme.foreground)
            .font_weight(FontWeight::SEMIBOLD),
            None => {
                let (low, high) = points.iter().fold((f64::MAX, f64::MIN), |(lo, hi), p| {
                    (lo.min(p.price), hi.max(p.price))
                });
                Label::new(format!(
                    "Low {} · High {}",
                    money(currency, low),
                    money(currency, high)
                ))
            }
        };
        let chart = PriceChart::new(
            Rc::from(points),
            px(height),
            price_chart::Colors {
                line: theme.chart_1,
                grid: theme.border.opacity(0.6),
                crosshair: theme.muted_foreground.opacity(0.5),
                surface: theme.popover,
            },
            self.chart_bounds.clone(),
        )
        .hover(self.price_hover)
        // A new card, series or period replays the draw-in.
        .with_animation(
            ElementId::Name(
                format!(
                    "price-chart-{}-{}-{}-{}",
                    page.card.id,
                    currency.as_str(),
                    finish.as_str(),
                    period.label()
                )
                .into(),
            ),
            // Cubic ease-out: a visible sweep that settles gently.
            Animation::new(CHART_ANIMATION).with_easing(|t| 1. - (1. - t).powi(3)),
            |chart, delta| chart.progress(delta),
        );

        v_flex()
            .pt(px(14.))
            .child(h_flex().justify_between().child(currencies).child(periods))
            .child(
                div()
                    .id("price-chart")
                    .mt_2()
                    .on_mouse_move(
                        cx.listener(|this, e: &MouseMoveEvent, _, cx| this.hover_chart(e, cx)),
                    )
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        if !*hovered && this.price_hover.is_some() {
                            this.price_hover = None;
                            cx.notify();
                        }
                    }))
                    .child(chart)
                    .test_support(),
            )
            .child(
                h_flex()
                    .mt_1()
                    .h(px(16.))
                    .justify_between()
                    .text_xs()
                    .text_color(muted)
                    .child(short_date(first.day))
                    .child(middle)
                    .child(short_date(last.day)),
            )
            .into_any_element()
    }

    /// A printing in the list: its picture, the set and number, and the price.
    fn render_printing(
        &mut self,
        p: &CardSummary,
        page: &CardPage,
        layout: Layout,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current = p.id == page.card.id;
        let image = p.image_normal.as_deref().and_then(|url| {
            let key = ImageKey::new(&p.id, 0, ImageSize::Normal);
            match self.images.update(cx, |store, _| store.request(&key, url)) {
                ImageState::Ready(path) => Some(path),
                _ => None,
            }
        });
        let muted = cx.theme().muted_foreground;
        let symbol =
            (page.sets.get(&p.set_code)).map(|set| self.symbols.render(set, 13., muted, cx));
        let market = Preferences::current(cx).marketplace;
        let price = [Finish::Nonfoil, Finish::Foil]
            .into_iter()
            .find_map(|finish| p.prices.on(market, finish))
            .map(|price| money(market.currency(), price));
        let number = format!("{} #{}", p.set_code.to_uppercase(), p.collector_number);
        let about = SharedString::from(format!(
            "{} · {number} · {}",
            p.set_name,
            title_case(&p.rarity)
        ));
        let theme = cx.theme();
        let radius = px(PRINTING_PICTURE * 0.045 + 1.);
        let accent = preferences::accent_text(cx);
        let picture = div()
            .relative()
            .flex_none()
            .w(px(PRINTING_PICTURE))
            .h(px(PRINTING_PICTURE * CARD_ASPECT))
            .rounded(radius)
            .bg(theme.muted)
            .children(image.map(|path| {
                img(path)
                    .image_cache(&self.decoded)
                    .size_full()
                    .rounded(radius)
            }));
        let price = div()
            .flex_none()
            .text_sm()
            .map(|s| match (&price, current) {
                (None, _) => s.text_color(muted),
                (_, true) => s.text_color(accent).font_weight(FontWeight::SEMIBOLD),
                _ => s,
            })
            .child(price.unwrap_or_else(|| "–".into()));
        let (tint, hover) = (theme.ring.opacity(0.09), theme.secondary_hover);
        let id = p.id.clone();
        h_flex()
            .id(ElementId::Name(format!("printing-{}", p.id).into()))
            .role(Role::Button)
            .aria_label(format!("{} #{}", p.set_name, p.collector_number))
            // As far to the right of the column as to the left.
            .w(px(layout.printings - 2. * (PADDING - PRINTING_PADDING)))
            .h(px(layout.row))
            .px(px(PRINTING_PADDING - 1.))
            .gap(px(11.))
            .rounded(theme.radius)
            .border_1()
            .border_color(if current {
                theme.ring
            } else {
                theme.transparent
            })
            .when(current, |s| s.bg(tint))
            .when(!current, |s| s.hover(|s| s.bg(hover)))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.pick_printing(id.clone(), cx)))
            .child(picture)
            .child(
                v_flex()
                    .id("caption")
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    // The name may be cut off.
                    .tooltip(move |window, cx| Tooltip::new(about.clone()).build(window, cx))
                    .child(
                        div()
                            .text_sm()
                            .line_height(px(17.))
                            .line_clamp(2)
                            .child(p.set_name.clone()),
                    )
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .line_height(px(17.))
                            .children(symbol)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(number),
                            )
                            .child(price),
                    ),
            )
            .test_support()
            .into_any_element()
    }

    /// The right column.
    fn render_info(
        &mut self,
        page: &CardPage,
        layout: Layout,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let heading = self.render_heading(page, cx);
        let room = layout.height - 2. * PADDING - HEADING_HEIGHT - SWITCH_HEIGHT;
        let body = if self.reference {
            div()
                .id("card-reference")
                .size_full()
                // Clear of the scrollbar.
                .pr(px(PADDING))
                .overflow_y_scroll()
                .track_scroll(&self.reference_scroll)
                .child(self.render_reference(page, cx))
        } else {
            // It only scrolls in a window too low for it.
            let chart = (room - OVERVIEW_HEIGHT).max(CHART_MIN_HEIGHT);
            div()
                .id("card-overview")
                .size_full()
                .pr(px(PADDING))
                .overflow_y_scroll()
                .child(self.render_price(page, cx))
                .child(self.render_chart(page, chart, cx))
                .children(self.render_collection(&page.card, cx))
        };
        let (icon, label) = match self.reference {
            true => (Icon::new(IconName::ArrowLeft), "Back to overview"),
            false => (
                Icon::default().data(include_bytes!("../assets/icons/book.svg")),
                "Rules & details",
            ),
        };
        let switch = Button::new("card-switch")
            .ghost()
            .small()
            .w_full()
            .h(ui::CONTROL_HEIGHT)
            .px(px(8.))
            .icon(icon)
            .accessibility_label(label)
            // To the left, a bit further from the icon than a button's label is.
            .child(div().flex_1().pl_1().child(Label::new(label).text_sm()))
            .children((!self.reference).then(|| Icon::new(IconName::ChevronRight).size_4()))
            .on_click(cx.listener(|this, _, _, cx| this.switch_reference(cx)));
        v_flex()
            .w(px(layout.info))
            .flex_none()
            .p(px(PADDING))
            .child(heading)
            .child(
                div()
                    .h(px(room))
                    .opacity(self.fade())
                    .relative()
                    .mr(px(-PADDING))
                    .child(body)
                    .when(self.reference, |s| {
                        s.vertical_scrollbar(&self.reference_scroll)
                    }),
            )
            .child(
                div()
                    .h(px(SWITCH_HEIGHT))
                    .pt_3()
                    // The icon lines up with what's above it.
                    .mx(px(-8.))
                    .child(switch),
            )
            .into_any_element()
    }

    /// The card, or why there's none.
    fn render_panel(
        &mut self,
        layout: Layout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let problem = match &self.state {
            State::Loaded(_) => None,
            State::Loading => Some("Loading…".into()),
            State::NotFound => Some("This card isn't in the catalog.".into()),
            State::Failed(e) => Some(format!("Couldn't load this card: {e}")),
        };
        let content = match (&self.state, problem) {
            (State::Loaded(page), _) => {
                let page = page.clone();
                h_flex()
                    .size_full()
                    .items_start()
                    .child(self.render_printings(&page, layout, cx))
                    .child(self.render_image(&page.card, px(layout.image), window, cx))
                    .child(self.render_info(&page, layout, cx))
                    .into_any_element()
            }
            (_, problem) => h_flex()
                .size_full()
                .justify_center()
                .children(problem.map(|text| message(text, cx)))
                .into_any_element(),
        };
        let theme = cx.theme();
        div()
            .id("card-panel")
            .occlude()
            .relative()
            .flex_none()
            .w(px(layout.width()))
            .h(px(layout.height))
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            // Drawn outside of the columns, which fill it.
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius_lg)
            .overflow_hidden()
            .child(content)
            .child(
                div()
                    .absolute()
                    .top(px(PADDING + 1.))
                    .right(px(PADDING))
                    .child(self.render_close(cx)),
            )
            .test_support()
            .into_any_element()
    }
}

/// The deck a card was opened from, `None` if it's gone.
fn in_deck(user: &UserData, context: &DeckSlot) -> Result<Option<InDeck>, String> {
    let DeckSlot { deck_id, slot } = context;
    let Some(list) = user.deck(deck_id)? else {
        return Ok(None);
    };
    let categories = user.offered_categories(deck_id, &list.cards)?.into();
    let mut printing = (list.cards.into_iter())
        .filter(|c| c.board == slot.board && c.card_id == slot.card_id)
        .collect::<Vec<_>>();
    let ix = (printing.iter())
        .position(|c| Some(c.finish) == slot.finish)
        // Of another printing, which may not be made in the finish the last one
        // had.
        .or_else(|| {
            (printing.iter()).position(|c| slot.finish.is_none_or(|f| !c.finishes.contains(&f)))
        });
    Ok(Some(InDeck {
        name: list.deck.name,
        card: ix.map(|ix| printing.swap_remove(ix)),
        categories,
    }))
}

/// Whether both are pages of the same card, with the same printings.
fn same_printings(a: &CardPage, b: &CardPage) -> bool {
    let (a, b) = (&a.printings, &b.printings);
    !a.is_empty() && a.iter().map(|p| &p.id).eq(b.iter().map(|p| &p.id))
}

/// The sizes of an open card, in pixels. They depend on the window only.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    top: f32,
    height: f32,
    /// The widths of the image and of the columns beside it.
    image: f32,
    printings: f32,
    info: f32,
    /// How many printings show, and how high each is.
    rows: usize,
    row: f32,
}

impl Layout {
    /// `slot` is whether there's the bar of a deck slot below.
    fn new(window: Size<Pixels>, slot: bool) -> Layout {
        let (width, height) = (f32::from(window.width), f32::from(window.height));
        let below = if slot { SLOT_GAP + SLOT_HEIGHT } else { 0. };
        // The higher the window, the more is left of it.
        let image = (0.3 * height + 245.)
            .min(height - 2. * MARGIN - below - PADDING - CONTROLS_HEIGHT)
            .min(IMAGE_WIDTH * CARD_ASPECT);
        let panel = (image + PADDING + CONTROLS_HEIGHT).round();
        let image = (image / CARD_ASPECT).floor();

        // As high as makes whole ones of them.
        let room = panel - 2. * PADDING - TITLE_HEIGHT - 2. * FIND_GAP - PAGES_HEIGHT;
        let room = room - f32::from(ui::CONTROL_HEIGHT);
        let rows = (room / PRINTING_HEIGHT).floor().max(1.);
        let printings = (0.22 * width)
            .clamp(PRINTINGS_WIDTH.0, PRINTINGS_WIDTH.1)
            .round();
        let info = (width - 2. * SIDE_ROOM - printings - image).floor();
        let top = ((height - panel) / 2.).min(height - MARGIN - below - panel);
        Layout {
            top: top.floor(),
            height: panel,
            image,
            printings,
            info: info.clamp(INFO_WIDTH.0, INFO_WIDTH.1),
            rows: rows as usize,
            row: (room / rows).floor(),
        }
    }

    fn width(&self) -> f32 {
        self.printings + self.image + self.info
    }
}

/// How a price went from `first` to `last`.
fn price_change(first: &PricePoint, last: &PricePoint, currency: Currency, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let change = last.price - first.price;
    let sign = if change < 0. { "−" } else { "+" };
    let pct = if first.price > 0. {
        format!(" ({sign}{:.1}%)", (change / first.price * 100.).abs())
    } else {
        String::new()
    };
    let (arrow, color) = if change > 0.005 {
        ("▲", theme.success)
    } else if change < -0.005 {
        ("▼", theme.danger)
    } else {
        ("■", theme.muted_foreground)
    };
    h_flex()
        .gap_1()
        .text_sm()
        .child(div().text_color(color).child(arrow))
        .child(format!("{sign}{}{pct}", money(currency, change.abs())))
        .into_any_element()
}

/// Piles of one printing sort by finish, condition (best first) and language.
fn pile_order(pile: &Slot) -> (Option<usize>, Option<usize>, Option<String>) {
    (
        Finish::ALL.iter().position(|f| *f == pile.finish),
        Condition::ALL.iter().position(|c| *c == pile.condition),
        pile.lang.clone(),
    )
}

/// The finish `picked`, or else one the card is made in: foil and etched stand
/// in for each other.
fn finish_in(page: &CardPage, picked: Finish) -> Finish {
    let finishes = finishes(page);
    let other = match picked {
        Finish::Nonfoil => Finish::Nonfoil,
        Finish::Foil => Finish::Etched,
        Finish::Etched => Finish::Foil,
    };
    ([picked, other].into_iter())
        .find(|f| finishes.contains(f))
        .unwrap_or_else(|| Finish::usual(&finishes))
}

/// The finishes a card is made in. Without knowing, nonfoil and foil, and
/// etched if there are prices for it.
fn finishes(page: &CardPage) -> Vec<Finish> {
    if !page.card.finishes.is_empty() {
        return page.card.finishes.clone();
    }
    let etched = page.prices.iter().any(|s| s.finish == Finish::Etched);
    (Finish::ALL.into_iter())
        .filter(|f| *f != Finish::Etched || etched)
        .collect()
}

fn faces_with_images(card: &CardDetail) -> Vec<&CardFace> {
    card.faces
        .iter()
        .filter(|f| f.image_large.is_some() || f.image_normal.is_some())
        .collect()
}

fn faced_images_len(state: &State) -> usize {
    match state {
        State::Loaded(page) => faces_with_images(&page.card).len().max(1),
        _ => 1,
    }
}

/// Prefer the large image, fall back to normal.
/// An image to draw.
struct Picture {
    image: Option<Arc<RenderImage>>,
    /// What it's made from, if it's a foil in its best resolution.
    foil: Option<FoilSource>,
    /// Whether there's none to wait for.
    missing: bool,
}

fn best<'a>(large: Option<&'a str>, normal: Option<&'a str>) -> Option<(ImageSize, &'a str)> {
    large
        .map(|u| (ImageSize::Large, u))
        .or_else(|| normal.map(|u| (ImageSize::Normal, u)))
}

fn stats(
    power: Option<&str>,
    toughness: Option<&str>,
    loyalty: Option<&str>,
    defense: Option<&str>,
) -> Option<String> {
    match (power, toughness, loyalty, defense) {
        (Some(p), Some(t), _, _) => Some(format!("{p}/{t}")),
        (_, _, Some(l), _) => Some(format!("Loyalty {l}")),
        (_, _, _, Some(d)) => Some(format!("Defense {d}")),
        _ => None,
    }
}

fn render_card_face(face: &CardFace, cx: &App) -> AnyElement {
    render_rules(
        Some(&face.name),
        face.mana_cost.as_deref(),
        face.type_line.as_deref(),
        face.oracle_text.as_deref(),
        stats(
            face.power.as_deref(),
            face.toughness.as_deref(),
            face.loyalty.as_deref(),
            face.defense.as_deref(),
        ),
        cx,
    )
}

/// What a card does, or one of its faces, `name`, for `cost`.
fn render_rules(
    name: Option<&str>,
    cost: Option<&str>,
    type_line: Option<&str>,
    oracle_text: Option<&str>,
    stats: Option<String>,
    cx: &App,
) -> AnyElement {
    v_flex()
        .gap_1()
        .text_sm()
        .children(name.map(|name| {
            let cost = cost.filter(|cost| !cost.is_empty()).map(|cost| {
                div()
                    .id(ElementId::Name(format!("face-cost-{name}").into()))
                    .flex_none()
                    .child(mana::mana_cost(cost, cx))
                    .test_support()
            });
            h_flex()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .min_w_0()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(name.to_string()),
                )
                .children(cost)
        }))
        .children(type_line.map(|t| {
            div()
                .text_color(cx.theme().muted_foreground)
                .child(t.to_string())
        }))
        .children(oracle_text.filter(|t| !t.is_empty()).map(|text| {
            v_flex()
                .gap_1()
                .children(text.lines().map(mana::rules_text))
        }))
        .children(stats.map(|s| div().font_weight(FontWeight::SEMIBOLD).child(s)))
        .into_any_element()
}

/// Who drew the printing, and when it came out.
fn render_printing_info(card: &CardDetail, cx: &App) -> AnyElement {
    let rows = (card.artist.clone().map(|artist| ("Artist", artist)))
        .into_iter()
        .chain([("Released", released(&card.released_at))]);
    v_flex()
        .gap_1()
        .text_sm()
        .child(section_title("Printing", cx))
        .children(rows.map(|(what, value)| detail(what, Label::new(value), cx)))
        .into_any_element()
}

/// A `YYYY-MM-DD` as it's written elsewhere.
fn released(date: &str) -> String {
    scrollrack_core::date::parse_ymd(date).map_or_else(|| date.to_string(), long_date)
}

/// How far back the price chart goes, counting back from the latest price.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PricePeriod {
    Days30,
    Days60,
    Days90,
}

impl PricePeriod {
    const ALL: [PricePeriod; 3] = [
        PricePeriod::Days30,
        PricePeriod::Days60,
        PricePeriod::Days90,
    ];

    fn label(self) -> &'static str {
        match self {
            PricePeriod::Days30 => "30D",
            PricePeriod::Days60 => "60D",
            PricePeriod::Days90 => "90D",
        }
    }

    fn days(self) -> i32 {
        match self {
            PricePeriod::Days30 => 30,
            PricePeriod::Days60 => 60,
            PricePeriod::Days90 => 90,
        }
    }
}

fn currency_label(currency: Currency) -> &'static str {
    match currency {
        Currency::Usd => "USD",
        Currency::Eur => "EUR",
        Currency::Tix => "TIX",
    }
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// `Dec 9`
fn short_date(day: i32) -> String {
    let (_, m, d) = scrollrack_core::date::civil_from_days(i64::from(day));
    format!("{} {d}", MONTHS[m as usize - 1])
}

/// `Dec 9, 2026`
fn long_date(day: i32) -> String {
    let (y, _, _) = scrollrack_core::date::civil_from_days(i64::from(day));
    format!("{}, {y}", short_date(day))
}

/// Every format the catalog knows, the main ones first, each an icon and its
/// name in the status's color; the status in words is the tooltip and what a
/// screen reader says.
fn render_legalities(card: &CardDetail, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let others = (format::ALL.iter()).filter(|f| !format::MAIN.contains(f));
    let cells = format::MAIN.iter().chain(others).map(|&key| {
        let status = (card.legalities.iter())
            .find(|(k, _)| *k == key)
            .map_or(Status::NotLegal, |(_, s)| *s);
        let (text, color, icon): (&'static str, _, &'static [u8]) = match status {
            Status::Legal => (
                "Legal",
                theme.success,
                include_bytes!("../assets/icons/legal.svg"),
            ),
            Status::Banned => (
                "Banned",
                theme.danger,
                include_bytes!("../assets/icons/banned.svg"),
            ),
            Status::Restricted => (
                "Restricted",
                theme.warning,
                include_bytes!("../assets/icons/restricted.svg"),
            ),
            Status::NotLegal => (
                "Not legal",
                theme.muted_foreground,
                include_bytes!("../assets/icons/not-legal.svg"),
            ),
        };
        let name = format::display_name(key).unwrap_or(key);
        h_flex()
            .id(ElementId::Name(format!("legality-{key}").into()))
            .gap(px(6.))
            .min_w_0()
            .text_color(color)
            .aria_label(format!("{name}: {text}"))
            .tooltip(move |window, cx| Tooltip::new(text).build(window, cx))
            .child(Icon::default().data(icon).size(px(14.)).flex_none())
            .child(Label::new(name).truncate())
    });
    v_flex()
        .gap_1()
        .text_sm()
        .child(section_title("Legality", cx))
        .child(
            div()
                .grid()
                .grid_cols(2)
                .gap_x_4()
                .gap_y_1()
                .children(cells),
        )
        .into_any_element()
}

/// A line of what there is to know: what, and its value.
fn detail(what: &'static str, value: Label, cx: &App) -> Stateful<Div> {
    h_flex()
        .id(what)
        .items_start()
        .child(
            div()
                .w(px(112.))
                .flex_none()
                // A label's, so the two line up.
                .line_height(rems(1.25))
                .text_color(cx.theme().muted_foreground)
                .child(what),
        )
        .child(value.flex_1().min_w_0())
}

fn title_case(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

impl Render for CardDetailView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let motion = cx.theme().motion_tokens().clone();
        let entrance = Transition::new(motion.duration_normal).easing(motion.easing_enter);
        let shown = Presence::new("card-detail", true)
            .transition(entrance)
            .sample(window, cx)
            .progress;

        let layout = Layout::new(window.viewport_size(), self.slot.is_some());
        self.advance(window, cx);
        let panel = self.render_panel(layout, window, cx);
        let (name, slot): (SharedString, _) = match &self.state {
            State::Loaded(page) => {
                let page = page.clone();
                (
                    page.card.name.clone().into(),
                    self.render_slot(&page.card, cx),
                )
            }
            _ => ("Card".into(), None),
        };

        let content = v_flex()
            .absolute()
            .inset_0()
            .items_center()
            .pt(px(layout.top + RISE * (1. - shown)))
            .gap(px(SLOT_GAP))
            .opacity(shown)
            .child(panel)
            .children(slot);
        let close = cx.listener(|_, _, _, cx| cx.emit(DetailEvent::Close));
        // A dialog opened from here goes over it.
        let topmost = !window.has_active_dialog(cx);
        let card = Dialog::new(cx)
            .layer(0, topmost)
            .focus_handle(self.focus.clone())
            .accessibility_label(name)
            .backdrop(div().size_full().bg(black().opacity(DIM * shown)))
            .popup(content)
            // There's nothing to confirm: enter presses the focused button.
            .on_ok(|_, _, cx| {
                cx.propagate();
                false
            })
            .on_close(close);
        div()
            .absolute()
            .inset_0()
            .occlude()
            .key_context(CONTEXT)
            .on_action(cx.listener(|this, _: &PreviousCard, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &NextCard, _, cx| this.step(true, cx)))
            .child(card)
    }
}

fn message(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    div()
        .p_4()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
        .into_any_element()
}

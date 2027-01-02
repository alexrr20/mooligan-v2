//! The user's profile, opened with the title bar's account button: a banner
//! and an avatar, which are the art of cards they pick, with their decks and
//! the best of their collection below, and the way to the account's settings.
//!
//! A profile is an account's: there's none while signed out. The username and
//! the pictures come from [`Friends`]' snapshot, so they show offline;
//! changing a picture goes to the server.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, label::Label, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, Corners, ElementId, Entity, EventEmitter, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, TestSupportExt as _, Window,
    black, div, linear_color_stop, linear_gradient, px, rgb, svg, white,
};
use scrollrack_core::art::Art;
use scrollrack_core::collection::{CollectionEntry, ListOptions, Sort, Stats};
use scrollrack_core::decks::DeckSummary;
use scrollrack_core::model::{Finish, Marketplace};

use crate::account_dialog;
use crate::app::Tab;
use crate::art_picker::{self, Purpose, art_banner, art_image};
use crate::card_detail::Listed;
use crate::card_grid;
use crate::decks_view::small_tile;
use crate::friends::Friends;
use crate::image_cache::{ImageStore, LruImageCache};
use crate::preferences::{self, Preferences};
use crate::sync::{FailureKind, FriendAction, Picture};
use crate::ui::{self, muted, section};
use crate::user_data::{Revision, UserData, run};

const MAX_WIDTH: f32 = 1240.;
const PADDING: f32 = 20.;
const BANNER_HEIGHT: f32 = 220.;
/// Where the banner is in its art, see [`art_banner`].
const BANNER_FOCUS: f32 = 0.25;
/// Behind both pictures until there's art: turquoise, which turns to blue
/// along the banner.
const FILL: u32 = 0x5ce9ec;
const BANNER_END: u32 = 0x00a6ff;
/// The initial on it.
const INK: u32 = 0x00444f;
const AVATAR: f32 = 112.;
/// The gap cut out of the banner around the avatar.
const AVATAR_RING: f32 = 5.;
/// How far the avatar reaches below the banner.
const AVATAR_BELOW: f32 = 60.;
const TILE_GAP: f32 = 16.;
/// The narrowest a deck gets.
const DECK_WIDTH: f32 = 180.;
/// How many rows there are of each.
const DECK_ROWS: usize = 2;
const CARD_ROWS: usize = 2;
/// Enough to fill the rows at the page's widest, with the smallest cards.
const CARDS: usize = 16;

pub enum ProfileEvent {
    OpenDeck(String),
    /// Open the card with this Scryfall id, as it is in the collection.
    OpenCard {
        card_id: String,
        finish: Finish,
    },
    Show(Tab),
}

/// The printings whose art is the avatar and the banner.
type Pictures = [Option<String>; 2];

struct Page {
    /// Those the catalog has.
    avatar: Option<Art>,
    banner: Option<Art>,
    decks: Vec<DeckSummary>,
    stats: Stats,
    /// The most valuable first.
    cards: Vec<CollectionEntry>,
}

pub struct ProfileView {
    user: UserData,
    friends: Entity<Friends>,
    /// `None` until loaded.
    page: Option<Result<Page, SharedString>>,
    load: Option<Task<()>>,
    /// Whether the page was ever looked at.
    shown: bool,
    /// What the page has, or will have once loaded; `None` signed out.
    pictures: Option<Pictures>,
    /// The picture the server is being told about.
    saving: Option<(Picture, Task<()>)>,
    revision: Revision,
    width: Pixels,
    images: Entity<ImageStore>,
    decoded: Entity<LruImageCache>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ProfileEvent> for ProfileView {}

impl ProfileView {
    /// Loads nothing until it's shown, see [`Self::show`].
    pub fn new(
        user: UserData,
        friends: Entity<Friends>,
        decoded: Entity<LruImageCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        let images = ImageStore::global(cx);
        let subscriptions = vec![
            cx.observe(&images, |_, _, cx| cx.notify()),
            cx.observe(&friends, |this, _, cx| this.friends_changed(cx)),
            cx.observe(&Revision::global(cx), |this, revision, cx| {
                let revision = *revision.read(cx);
                if revision != this.revision {
                    this.revision = revision;
                    if this.shown {
                        this.show(cx);
                    }
                }
            }),
            preferences::on_marketplace(cx, |this, cx| {
                if this.shown {
                    this.show(cx);
                }
            }),
        ];
        Self {
            user,
            friends,
            page: None,
            load: None,
            shown: false,
            pictures: None,
            saving: None,
            revision: Revision::current(cx),
            width: px(MAX_WIDTH),
            images,
            decoded,
            _subscriptions: subscriptions,
        }
    }

    /// Call when the page is shown: brings the page up to date.
    pub fn show(&mut self, cx: &mut Context<Self>) {
        self.shown = true;
        self.pictures = self.pictures_now(cx);
        let Some(pictures) = self.pictures.clone() else {
            self.page = None;
            self.load = None;
            self.saving = None;
            cx.notify();
            return;
        };
        let user = self.user.clone();
        let market = Preferences::current(cx).marketplace;
        self.load = Some(run(
            cx,
            move || load(&user, pictures, market),
            |this, page, cx| {
                this.page = Some(page.map_err(SharedString::from));
                cx.notify();
            },
        ));
    }

    /// The account's pictures, `None` while signed out.
    fn pictures_now(&self, cx: &App) -> Option<Pictures> {
        let friends = self.friends.read(cx);
        friends.signed_in().then(|| {
            let profile = friends.snapshot().map(|s| &s.profile);
            [Picture::Avatar, Picture::Banner]
                .map(|picture| profile.and_then(|p| picture.of(p)).map(str::to_string))
        })
    }

    fn friends_changed(&mut self, cx: &mut Context<Self>) {
        if self.shown && self.pictures_now(cx) != self.pictures {
            self.show(cx);
        }
        // For the username.
        cx.notify();
    }

    /// The cards of the collection listed, in order.
    pub fn listed(&self) -> Vec<Listed> {
        match &self.page {
            Some(Ok(page)) => (page.cards.iter())
                .filter(|e| e.card.is_some())
                .map(|e| Listed {
                    finish: Some(e.finish),
                    ..Listed::new(e.card_id.clone())
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The width the page gets, which decides its layout.
    pub fn set_width(&mut self, width: Pixels) {
        self.width = width;
    }

    /// The printings shown as the avatar and the banner, `None` without a page.
    #[cfg(test)]
    pub fn pictures(&self) -> Option<Pictures> {
        let page = self.page.as_ref()?.as_ref().unwrap();
        Some([&page.avatar, &page.banner].map(|art| art.as_ref().map(|a| a.card_id.clone())))
    }

    fn choose(&mut self, picture: Picture, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving.is_some() {
            return;
        }
        let snapshot = self.friends.read(cx).snapshot();
        let current = snapshot.and_then(|s| picture.of(&s.profile).map(str::to_string));
        let this = cx.entity().downgrade();
        art_picker::open(
            self.user.clone(),
            Purpose::Profile(picture),
            current,
            self.decoded.clone(),
            window,
            cx,
            move |card_id, window, cx| {
                let _ = this.update(cx, |this, cx| this.save(picture, card_id, window, cx));
            },
        );
    }

    /// Tell the server. The page follows [`Friends`], which has the new
    /// profile once it's saved.
    fn save(
        &mut self,
        picture: Picture,
        card_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let action = FriendAction::SetPicture(picture, card_id);
        let task = (self.friends).update(cx, |friends, cx| friends.act(action, cx));
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving = None;
                if let Err(failure) = result
                    // The page goes away when the sign-in is over.
                    && !matches!(failure.kind, FailureKind::Expired | FailureKind::SignedOut)
                {
                    let what = match picture {
                        Picture::Avatar => "avatar",
                        Picture::Banner => "banner",
                    };
                    let message = format!("Couldn't change your {what}. {}", failure.message);
                    ui::notify_error(message, window, cx);
                }
                cx.notify();
            });
        });
        self.saving = Some((picture, task));
        cx.notify();
    }

    fn is_saving(&self, picture: Picture) -> bool {
        matches!(self.saving, Some((saving, _)) if saving == picture)
    }

    fn render_banner(&self, page: &Page, cx: &mut Context<Self>) -> AnyElement {
        let art = page.banner.as_ref();
        let radii = Corners::all(cx.theme().radius_lg);
        let image = art.and_then(|art| {
            art_banner(
                art,
                BANNER_FOCUS,
                radii,
                None,
                &self.images,
                &self.decoded,
                cx,
            )
        });
        let artist = art.and_then(|art| art.artist.clone());
        let radius = cx.theme().radius_lg;
        div()
            .relative()
            .h(px(BANNER_HEIGHT))
            .rounded(radius)
            .bg(linear_gradient(
                120.,
                linear_color_stop(rgb(FILL), 0.),
                linear_color_stop(rgb(BANNER_END), 1.),
            ))
            .children(image)
            .child(
                h_flex()
                    .id("profile-banner")
                    .role(Role::Button)
                    .aria_label("Change banner")
                    .absolute()
                    .top_3()
                    .right_3()
                    .px_3()
                    .h(px(28.))
                    .gap_1()
                    .rounded_full()
                    // Readable on any art.
                    .bg(black().opacity(0.6))
                    .hover(|s| s.bg(black().opacity(0.8)))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(white())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.choose(Picture::Banner, window, cx);
                    }))
                    .child(edit_icon(white()))
                    .child(if self.is_saving(Picture::Banner) {
                        "Saving…"
                    } else {
                        "Change banner"
                    })
                    .test_support(),
            )
            .children(artist.map(|artist| {
                div()
                    .absolute()
                    .bottom_3()
                    .right_3()
                    .px_2()
                    .py(px(2.))
                    .rounded_full()
                    .bg(black().opacity(0.6))
                    .text_xs()
                    .text_color(white().opacity(0.9))
                    .child(Label::new(format!("Art by {artist}")))
            }))
            .into_any_element()
    }

    fn render_avatar(
        &self,
        page: &Page,
        username: Option<&str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let art = page.avatar.as_ref();
        let image = art.and_then(|art| art_image(art, &self.images, &self.decoded, cx));
        let tooltip: SharedString = match art.and_then(|art| art.artist.as_ref()) {
            Some(artist) => format!("Change avatar · Art by {artist}").into(),
            None => "Change avatar".into(),
        };
        let theme = cx.theme();
        // The initial stands in for the art, or a figure where there's no name.
        let stand_in = match username.and_then(|name| name.chars().next()) {
            Some(initial) => div()
                .text_size(px(48.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(initial.to_uppercase().to_string())
                .into_any_element(),
            None => svg()
                .data(include_bytes!("../assets/icons/profile.svg").as_slice())
                .size(px(56.))
                .text_color(rgb(INK))
                .into_any_element(),
        };
        div()
            .id("profile-avatar")
            .role(Role::Button)
            .aria_label("Change avatar")
            .group("avatar")
            .relative()
            .flex_none()
            .size(px(AVATAR + 2. * AVATAR_RING))
            .p(px(AVATAR_RING))
            .rounded_full()
            .bg(theme.background)
            .cursor_pointer()
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .on_click(cx.listener(|this, _, window, cx| {
                this.choose(Picture::Avatar, window, cx);
            }))
            .child(
                div()
                    .relative()
                    .size(px(AVATAR))
                    .rounded_full()
                    .bg(rgb(FILL))
                    .text_color(rgb(INK))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(stand_in)
                    .children(image.map(|image| image.rounded_full()))
                    .when(self.is_saving(Picture::Avatar), |s| s.opacity(0.5)),
            )
            .child(
                div()
                    .absolute()
                    .bottom(px(AVATAR_RING))
                    .right(px(AVATAR_RING))
                    .size(px(30.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border_2()
                    .border_color(theme.background)
                    .bg(theme.secondary)
                    .group_hover("avatar", |s| s.bg(theme.secondary_hover))
                    .child(edit_icon(theme.foreground)),
            )
            .test_support()
            .into_any_element()
    }

    /// The banner, with the avatar over its lower edge beside the name.
    fn render_header(&self, page: &Page, cx: &mut Context<Self>) -> AnyElement {
        let username = (self.friends.read(cx).snapshot()).and_then(|s| s.profile.username.clone());
        let banner = self.render_banner(page, cx);
        let avatar = self.render_avatar(page, username.as_deref(), cx);
        let muted_foreground = cx.theme().muted_foreground;
        let figure = |value: String, label: &'static str| {
            v_flex()
                .items_end()
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(value),
                )
                .child(div().text_xs().text_color(muted_foreground).child(label))
        };
        let stats = &page.stats;
        let market = Preferences::current(cx).marketplace;
        v_flex()
            .child(banner)
            .child(
                h_flex()
                    .mt(px(AVATAR_BELOW - AVATAR - 2. * AVATAR_RING))
                    .pl_4()
                    .gap_4()
                    .items_end()
                    .child(avatar)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .h(px(AVATAR_BELOW))
                            .gap_6()
                            .child(
                                Label::new(username.unwrap_or_else(|| "Your profile".into()))
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_2xl()
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .child(figure(ui::count(page.decks.len() as u32), "Decks"))
                            .child(figure(ui::count(stats.copies), "Cards"))
                            .child(figure(ui::count(stats.cards), "Unique"))
                            .child(figure(ui::price(stats.value(market), cx), "Value"))
                            .child(self.render_settings(cx)),
                    ),
            )
            .into_any_element()
    }

    fn render_settings(&self, cx: &App) -> AnyElement {
        account_dialog::settings_button(self.friends.read(cx).account(), cx)
    }

    /// `width` is what a row of tiles gets, here and below.
    fn render_decks(&self, page: &Page, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let decks = &page.decks;
        let columns = ui::columns(width, DECK_WIDTH, TILE_GAP);
        let tile = px(ui::column_width(width, columns, TILE_GAP));
        let all = match decks.len() {
            0 => "Open".to_string(),
            n => format!("All {}", ui::plural(n as u32, "deck", "decks")),
        };
        let body = if decks.is_empty() {
            muted("No decks yet.", cx)
        } else {
            let tiles: Vec<AnyElement> = (decks.iter().take(columns * DECK_ROWS))
                .map(|deck| {
                    let id = deck.deck.id.clone();
                    small_tile("profile-deck", deck, tile, &self.images, &self.decoded, cx)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(ProfileEvent::OpenDeck(id.clone()));
                        }))
                        .test_support()
                        .into_any_element()
                })
                .collect();
            grid(columns, TILE_GAP, tiles)
        };
        section("Decks", Some(link("profile-decks", all, Tab::Decks, cx)))
            .child(body)
            .into_any_element()
    }

    fn render_collection(&self, page: &Page, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let (columns, tile) = card_grid::tiles(width, cx);
        let tiles: Vec<AnyElement> = (page.cards.iter().take(columns * CARD_ROWS))
            .map(|entry| self.render_card(entry, tile, cx))
            .collect();
        let copies = page.stats.copies;
        let (all, body) = if copies == 0 {
            (
                "Open".to_string(),
                muted("No cards in your collection yet.", cx),
            )
        } else {
            (
                format!("All {}", ui::plural(copies, "card", "cards")),
                grid(columns, card_grid::TILE_GAP, tiles),
            )
        };
        let link = link("profile-collection", all, Tab::Collection, cx);
        section("Collection", Some(link))
            .child(body)
            .into_any_element()
    }

    fn render_card(
        &self,
        entry: &CollectionEntry,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Without a card it's worth nothing, and so after all that have one.
        let Some(card) = &entry.card else {
            return div().w(width).into_any_element();
        };
        let (images, decoded) = (&self.images, &self.decoded);
        let picture = card_grid::picture(card, entry.finish, width, images, decoded, cx);
        let (card_id, finish) = (card.id.clone(), entry.finish);
        let mut facts: Vec<String> = Vec::new();
        let market = Preferences::current(cx).marketplace;
        facts.extend(entry.unit_price(market).map(|p| ui::price(p, cx)));
        if entry.quantity > 1 {
            facts.push(format!("{} copies", ui::count(entry.quantity)));
        }
        v_flex()
            .id(ElementId::Name(format!("profile-card-{}", entry.id).into()))
            .w(width)
            .flex_none()
            .cursor_pointer()
            .on_click(cx.listener(move |_, _, _, cx| {
                let card_id = card_id.clone();
                cx.emit(ProfileEvent::OpenCard { card_id, finish });
            }))
            .child(picture)
            .child(div().pt_1().truncate().text_xs().child(card.name.clone()))
            .child(muted(facts.join(" · "), cx))
            .test_support()
            .into_any_element()
    }
}

fn load(user: &UserData, [avatar, banner]: Pictures, market: Marketplace) -> Result<Page, String> {
    let art = |card_id: Option<String>| match card_id {
        Some(id) => user.art(&id),
        None => Ok(None),
    };
    let options = ListOptions {
        sort: Sort::Value,
        market,
        limit: CARDS,
        ..ListOptions::default()
    };
    let (_, collection, _) = user.collection(None, &options)?;
    Ok(Page {
        avatar: art(avatar)?,
        banner: art(banner)?,
        decks: user.list_decks()?,
        stats: collection.stats,
        cards: collection.page.entries,
    })
}

fn edit_icon(color: Hsla) -> impl IntoElement {
    svg()
        .data(include_bytes!("../assets/icons/edit.svg").as_slice())
        .size(px(14.))
        .flex_none()
        .text_color(color)
}

/// Not wrapped by their widths: those are rounded to the screen's pixels, and
/// may come to more than the page's.
fn grid(columns: usize, gap: f32, tiles: Vec<AnyElement>) -> AnyElement {
    div()
        .grid()
        .grid_cols(columns as u16)
        .gap(px(gap))
        .children(tiles)
        .into_any_element()
}

/// A button to another tab.
fn link(
    id: &'static str,
    label: impl Into<SharedString>,
    tab: Tab,
    cx: &mut Context<ProfileView>,
) -> AnyElement {
    Button::new(id)
        .ghost()
        .small()
        .label(label)
        .on_click(cx.listener(move |_, _, _, cx| cx.emit(ProfileEvent::Show(tab))))
        .into_any_element()
}

impl Render for ProfileView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = f32::from(self.width).min(MAX_WIDTH) - 2. * PADDING;
        let content = match &self.page {
            None => Vec::new(),
            Some(Err(e)) => vec![
                muted(format!("Couldn't load your profile: {e}"), cx),
                self.render_settings(cx),
            ],
            Some(Ok(page)) => vec![
                self.render_header(page, cx),
                self.render_decks(page, width, cx),
                self.render_collection(page, width, cx),
            ],
        };
        div().id("profile").size_full().overflow_y_scroll().child(
            v_flex()
                .w(px(width + 2. * PADDING))
                .mx_auto()
                .px(px(PADDING))
                .pt_4()
                .pb_6()
                .gap_6()
                .children(content),
        )
    }
}

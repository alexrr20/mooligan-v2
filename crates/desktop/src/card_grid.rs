//! The results grid: card images in rows, virtualized with `uniform_list`
//! so only visible rows are laid out and only their images are fetched.

use std::ops::Range;
use std::sync::Arc;

use gpui_kit::component::label::Label;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::{
    Anchor, AnyElement, App, Context, Div, Edges, ElementId, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, Rgba, ScrollStrategy,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, UniformListScrollHandle,
    Window, anchored, deferred, div, linear_color_stop, linear_gradient, px, rgb, uniform_list,
};
use scrollrack_core::model::{CardSummary, Finish};

use crate::image_cache::{ImageKey, ImageSize, ImageState, ImageStore, LruImageCache, card_image};
use crate::mana;
use crate::preferences::Preferences;
use crate::ui;

/// Scryfall card images are 488×680.
pub const CARD_ASPECT: f32 = 680. / 488.;
/// Left and right of a page that's all grid, in line with its header.
pub const PADDING: f32 = 20.;
pub const TILE_GAP: f32 = 12.;
/// A card's name under its image, and what's between them.
const LABEL_HEIGHT: f32 = 20.;
const LABEL_GAP: f32 = 4.;

/// The line of controls under a tile's image.
pub const TILE_FOOTER: f32 = 28.;
/// Under narrower tiles the controls have smaller text, to fit.
const ROOMY_FOOTER: f32 = 164.;

/// What [`game_changer_chip`] is short for.
pub const GAME_CHANGER: &str = "Game changer";

/// Width of the image shown next to a hovered card.
const PREVIEW_WIDTH: f32 = 260.;
/// Around the preview: to what it's beside, and to the window's edges.
const PREVIEW_GAP: f32 = 12.;
/// What a [`preview`] takes of the width.
pub const PREVIEW_ROOM: f32 = PREVIEW_GAP + PREVIEW_WIDTH;

pub enum GridEvent {
    Open(CardSummary),
}

pub struct CardGrid {
    cards: Arc<[CardSummary]>,
    selected: Option<String>,
    /// Width available to the grid, set by the parent from the window size.
    width: Pixels,
    columns: usize,
    card_width: Pixels,
    scroll: UniformListScrollHandle,
    images: Entity<ImageStore>,
    decoded: Entity<LruImageCache>,
}

impl EventEmitter<GridEvent> for CardGrid {}

impl CardGrid {
    pub fn new(decoded: Entity<LruImageCache>, cx: &mut Context<Self>) -> Self {
        let images = ImageStore::global(cx);
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        Self {
            cards: Arc::from([]),
            selected: None,
            width: px(800.),
            columns: 1,
            card_width: px(0.),
            scroll: UniformListScrollHandle::new(),
            images,
            decoded,
        }
    }

    pub fn set_cards(&mut self, cards: Arc<[CardSummary]>, cx: &mut Context<Self>) {
        self.cards = cards;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    /// The same cards, as they are now: leaves the grid where it is.
    pub fn update_cards(&mut self, cards: Arc<[CardSummary]>, cx: &mut Context<Self>) {
        self.cards = cards;
        cx.notify();
    }

    /// The cards shown, in order.
    pub fn card_ids(&self) -> Vec<String> {
        self.cards.iter().map(|c| c.id.clone()).collect()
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

    fn layout(&mut self, window: &Window, cx: &mut Context<Self>) {
        (self.columns, self.card_width) = tiles(f32::from(self.width) - 2. * PADDING, cx);
        let under = LABEL_GAP + LABEL_HEIGHT;
        reserve(
            &self.decoded,
            self.columns,
            self.card_width,
            under,
            window,
            cx,
        );
    }

    fn render_rows(&mut self, rows: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let columns = self.columns;
        rows.map(|row| {
            let start = row * columns;
            let end = (start + columns).min(self.cards.len());
            div()
                .flex()
                .gap(px(TILE_GAP))
                .px(px(PADDING))
                .pb(px(TILE_GAP))
                .children((start..end).map(|ix| self.render_card(ix, cx)))
                .into_any_element()
        })
        .collect()
    }

    fn render_card(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let card = self.cards[ix].clone();
        let width = self.card_width;
        let selected = self.selected.as_deref() == Some(card.id.as_str());

        let (images, decoded) = (&self.images, &self.decoded);
        let mut picture = picture(&card, Finish::Nonfoil, width, images, decoded, cx);
        let theme = cx.theme();
        if selected {
            picture = picture.border_color(theme.ring);
        }
        let open = card.clone();
        v_flex()
            .id(ElementId::Name(format!("card-{}", card.id).into()))
            .w(width)
            .flex_none()
            .gap(px(LABEL_GAP))
            .cursor_pointer()
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(GridEvent::Open(open.clone()))))
            .test_support()
            .child(picture)
            .child(
                div()
                    .h(px(LABEL_HEIGHT))
                    .text_xs()
                    .truncate()
                    .text_color(if selected {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    })
                    .child(card.name.clone()),
            )
            .into_any_element()
    }
}

/// A card's [`face`] that lights up under the pointer.
pub fn picture(
    card: &CardSummary,
    finish: Finish,
    width: Pixels,
    images: &Entity<ImageStore>,
    decoded: &Entity<LruImageCache>,
    cx: &mut App,
) -> Div {
    let ring = cx.theme().ring;
    face(card, finish, width, images, decoded, cx).hover(|s| s.border_color(ring))
}

/// A card's image, or what's known of the card until there is one. A foil
/// shines.
pub fn face(
    card: &CardSummary,
    finish: Finish,
    width: Pixels,
    images: &Entity<ImageStore>,
    decoded: &Entity<LruImageCache>,
    cx: &mut App,
) -> Div {
    let image = card.image_normal.as_deref().map(|url| {
        let key = ImageKey::new(&card.id, 0, ImageSize::Normal);
        images.update(cx, |store, _| store.request(&key, url))
    });
    let radius = width * 0.045;
    let image = match image {
        Some(ImageState::Ready(path)) => Some(
            card_image(path, card.foiling.on(finish), decoded)
                .absolute()
                .inset_0()
                .size_full()
                .rounded(radius),
        ),
        _ => None,
    };
    let theme = cx.theme();
    div()
        .relative()
        .w(width)
        .h(width * CARD_ASPECT)
        .rounded(radius)
        .border_1()
        .border_color(theme.border)
        .bg(theme.muted)
        .overflow_hidden()
        // Placeholder text sits underneath; the image covers it once loaded.
        .child(placeholder(card, finish, cx))
        .children(image)
        // Across from what else there's to say, in the other corner.
        .children(card.game_changer.then(|| {
            div()
                .absolute()
                .bottom(px(8.))
                .right(px(8.))
                .rounded(px(4.))
                .shadow_sm()
                .child(game_changer_chip(&card.id))
        }))
}

/// Instead of a [`face`], for a card the catalog doesn't have.
pub fn unknown(name: impl IntoElement, finish: Finish, width: Pixels, cx: &App) -> Div {
    let theme = cx.theme();
    v_flex()
        .gap_1()
        .w(width)
        .h(width * CARD_ASPECT)
        .p_3()
        .rounded(width * 0.045)
        .border_1()
        .border_color(theme.border)
        .bg(theme.muted)
        .text_sm()
        .child(name)
        .children(finish_chip(finish).map(|chip| h_flex().child(chip)))
}

/// The image of a hovered card, over everything else and inside the window.
/// Put it in what it's for, and say where its left edge goes.
pub fn preview(
    card: &CardSummary,
    finish: Finish,
    images: &Entity<ImageStore>,
    decoded: &Entity<LruImageCache>,
    cx: &mut App,
) -> Div {
    let picture = face(card, finish, px(PREVIEW_WIDTH), images, decoded, cx);
    div().absolute().top_1_2().child(deferred(
        anchored()
            .anchor(Anchor::LeftCenter)
            .snap_to_window_with_margin(Edges::all(px(PREVIEW_GAP)))
            .child(
                div()
                    .id("card-preview")
                    .flex_none()
                    .pl(px(PREVIEW_GAP))
                    .child(picture.flex_none().shadow_lg())
                    .test_support(),
            ),
    ))
}

/// How many cards go side by side in `width`, and how wide they are, by the
/// size picked in the settings. Every grid of cards goes by this, so that
/// those with the same room look the same.
pub fn tiles(width: f32, cx: &App) -> (usize, Pixels) {
    let least = Preferences::current(cx).card_size.min_width();
    let width = width.max(least);
    let columns = ui::columns(width, least, TILE_GAP);
    (columns, px(ui::column_width(width, columns, TILE_GAP)))
}

/// Keep the images of a grid as high as the window decoded, and as many just
/// out of view. `under` is the height of what's below each.
pub fn reserve(
    decoded: &Entity<LruImageCache>,
    columns: usize,
    width: Pixels,
    under: f32,
    window: &Window,
    cx: &mut App,
) {
    let line = f32::from(width * CARD_ASPECT) + under + TILE_GAP;
    let lines = f32::from(window.viewport_size().height) / line;
    let images = 2 * columns * lines.ceil() as usize;
    decoded.update(cx, |decoded, _| decoded.reserve(images));
}

/// For the controls under a tile of this width.
pub fn footer(width: Pixels) -> Div {
    let footer = h_flex().h(px(TILE_FOOTER)).gap(px(2.));
    match f32::from(width) < ROOMY_FOOTER {
        true => footer.text_xs(),
        false => footer.text_sm(),
    }
}

/// Says that a card is foil or etched, where there's no picture to show it.
pub fn finish_chip(finish: Finish) -> Option<Div> {
    let (label, from, to) = match finish {
        Finish::Nonfoil => return None,
        Finish::Foil => ("Foil", rgb(0xa5e3f0), rgb(0xf0b8dc)),
        Finish::Etched => ("Etched", rgb(0xf0dda5), rgb(0xd3b98c)),
    };
    let shine = linear_gradient(110., linear_color_stop(from, 0.), linear_color_stop(to, 1.));
    let ink = rgb(0x2b2435);
    Some(chip().bg(shine).child(Label::new(label).text_color(ink)))
}

/// The color that stands for game changers, and the ink on it.
pub fn game_changer_colors() -> (Rgba, Rgba) {
    (rgb(0x6d3fc4), rgb(0xffffff))
}

/// Says that a card is a game changer, in short. `of` sets it apart from
/// those of other cards.
pub fn game_changer_chip(of: &str) -> AnyElement {
    let (color, ink) = game_changer_colors();
    chip()
        .id(ElementId::Name(format!("game-changer-{of}").into()))
        .bg(color)
        .child(Label::new("GC").text_color(ink))
        .tooltip(|window, cx| Tooltip::new(GAME_CHANGER).build(window, cx))
        .test_support()
        .into_any_element()
}

/// A small label on a card, without its colors and text.
pub fn chip() -> Div {
    div()
        .flex_none()
        .px(px(5.))
        .rounded(px(4.))
        .text_size(px(10.))
        .line_height(px(15.))
        .font_weight(FontWeight::SEMIBOLD)
}

fn placeholder(card: &CardSummary, finish: Finish, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    v_flex()
        .absolute()
        .inset_0()
        .p_3()
        .gap_1()
        .text_xs()
        .text_color(theme.muted_foreground)
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(card.name.clone()),
        )
        .children(card.mana_cost.as_deref().map(|c| mana::mana_cost(c, cx)))
        .children(card.type_line.clone())
        .children(finish_chip(finish).map(|chip| h_flex().child(chip)))
}

impl Render for CardGrid {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.layout(window, cx);
        let rows = self.cards.len().div_ceil(self.columns);
        if rows == 0 {
            return div().size_full().into_any_element();
        }
        div()
            .size_full()
            .relative()
            .child(
                uniform_list(
                    "card-grid",
                    rows,
                    cx.processor(|this, range, _, cx| this.render_rows(range, cx)),
                )
                .track_scroll(&self.scroll)
                .pt(px(PADDING))
                .size_full(),
            )
            .vertical_scrollbar(&self.scroll)
            .into_any_element()
    }
}

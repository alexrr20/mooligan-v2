//! The card detail side panel: one printing's image, rules text, set info,
//! prices and legality, plus the list of other printings.
//!
//! The panel scrolls as a virtualized `list`: item 0 is everything above the
//! printings, then one item per printing. Staples like Sol Ring have well
//! over a hundred printings, and laying all of them out on every scroll frame
//! made scrolling stutter; now only the rows on screen are rendered.

use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, ListAlignment, ListState, ParentElement as _, Pixels,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window, div, img,
    list, px,
};
use mooligan_core::cards::{CardDetail, CardFace};
use mooligan_core::model::CardSummary;
use mooligan_core::model::format::{self, Status};

use crate::card_grid::CARD_ASPECT;
use crate::catalog::{CardPage, Catalog};
use crate::image_cache::{ImageKey, ImageSize, ImageState, ImageStore, LruImageCache};

pub const PANEL_WIDTH: f32 = 440.;
const PADDING: f32 = 16.;
/// Approximate height of one printing row (plus its gap): a hint so the
/// scrollbar is sized right before rows are measured.
const PRINTING_ROW_HEIGHT: f32 = 32.;
/// Extra height rendered above and below the visible area while scrolling.
const OVERDRAW: f32 = 200.;

pub enum DetailEvent {
    Close,
    /// Another printing was opened from the printings list.
    Opened(String),
}

enum State {
    Loading,
    Loaded(Rc<CardPage>),
    NotFound,
    Failed(SharedString),
}

pub struct CardDetailView {
    catalog: Catalog,
    card_id: String,
    state: State,
    /// Which face's image is shown, for cards whose faces have their own.
    face: usize,
    load: Option<Task<()>>,
    /// Scroll state of the panel body: the card itself, then its printings.
    list: ListState,
    images: Entity<ImageStore>,
    decoded: Entity<LruImageCache>,
}

impl EventEmitter<DetailEvent> for CardDetailView {}

impl CardDetailView {
    pub fn new(catalog: Catalog, decoded: Entity<LruImageCache>, cx: &mut Context<Self>) -> Self {
        let images = ImageStore::global(cx);
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        Self {
            catalog,
            card_id: String::new(),
            state: State::Loading,
            face: 0,
            load: None,
            list: ListState::new(0, ListAlignment::Top, px(OVERDRAW)),
            images,
            decoded,
        }
    }

    pub fn show(&mut self, id: &str, cx: &mut Context<Self>) {
        if id == self.card_id && !matches!(self.state, State::Failed(_)) {
            return;
        }
        self.card_id = id.to_string();
        self.face = 0;
        // Keep showing the previous card until the new one arrives (no flash),
        // unless there is nothing useful on screen.
        if !matches!(self.state, State::Loaded(_)) {
            self.state = State::Loading;
        }
        let catalog = self.catalog.clone();
        let task_id = id.to_string();
        let work = cx.background_spawn(async move { catalog.card_page(&task_id) });
        self.load = Some(cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.state = match result {
                    Ok(Some(page)) => State::Loaded(Rc::new(page)),
                    Ok(None) => State::NotFound,
                    Err(e) => State::Failed(e.into()),
                };
                // Back to the top, and remeasure: the new card's rows differ.
                match &this.state {
                    State::Loaded(page) => this.list.reset_with_uniform_height(
                        1 + page.printings.len(),
                        px(PRINTING_ROW_HEIGHT),
                    ),
                    _ => this.list.reset(0),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn render_image(
        &mut self,
        card: &CardDetail,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let height = width * CARD_ASPECT;
        let faced_images = faces_with_images(card);
        let (face, url) = if faced_images.len() > 1 {
            let face = self.face.min(faced_images.len() - 1);
            let f = faced_images[face];
            (
                face,
                best(f.image_large.as_deref(), f.image_normal.as_deref()),
            )
        } else {
            (
                0,
                best(card.images.large.as_deref(), card.images.normal.as_deref()),
            )
        };
        let state = url.map(|(size, url)| {
            let key = ImageKey::new(&card.id, face, size);
            self.images.update(cx, |store, _| store.request(&key, url))
        });

        let theme = cx.theme();
        let label = match &state {
            None | Some(ImageState::Unavailable) => "No image",
            _ => "Loading image…",
        };
        let frame = div()
            .relative()
            .w(width)
            .h(height)
            .rounded(width * 0.045)
            .overflow_hidden()
            .bg(theme.muted)
            .flex()
            .items_center()
            .justify_center()
            .text_sm()
            .text_color(theme.muted_foreground)
            .child(label)
            .children(match state {
                Some(ImageState::Ready(path)) => Some(
                    img(path)
                        .image_cache(&self.decoded)
                        .absolute()
                        .inset_0()
                        .size_full()
                        // Clip the image itself: a parent's overflow_hidden
                        // clips to a rectangle, not to rounded corners.
                        .rounded(width * 0.045),
                ),
                _ => None,
            });

        let flip = (faced_images.len() > 1).then(|| {
            Button::new("flip")
                .small()
                .outline()
                .label("Flip")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.face = (face + 1) % faced_images_len(&this.state);
                    cx.notify();
                }))
        });
        v_flex()
            .gap_2()
            .items_center()
            .child(frame)
            .children(flip)
            .into_any_element()
    }

    /// One item of the panel's list: the card itself, or a printing row.
    fn render_item(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let State::Loaded(page) = &self.state else {
            return div().into_any_element();
        };
        let page = page.clone();
        if ix == 0 {
            return div()
                .p(px(PADDING))
                .pb_1()
                .child(self.render_card(&page, cx))
                .into_any_element();
        }
        let last = ix == page.printings.len();
        match page.printings.get(ix - 1) {
            Some(printing) => div()
                .px(px(PADDING))
                .pb(px(if last { PADDING } else { 4. }))
                .child(self.render_printing(printing, &page.card.id, cx))
                .into_any_element(),
            None => div().into_any_element(),
        }
    }

    fn render_card(&mut self, page: &CardPage, cx: &mut Context<Self>) -> AnyElement {
        let card = &page.card;
        let image_width = px(PANEL_WIDTH - 2. * PADDING);
        let mut body = v_flex()
            .gap_4()
            .child(self.render_image(card, image_width, cx));

        if card.faces.is_empty() {
            body = body.child(render_face(
                &card.name,
                card.mana_cost.as_deref(),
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

        body.child(render_printing_info(card, cx))
            .child(render_legalities(card, cx))
            .child(section_title(
                format!("Printings ({})", page.printings.len()),
                cx,
            ))
            .into_any_element()
    }

    fn render_printing(
        &self,
        p: &CardSummary,
        open_id: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let current = p.id == open_id;
        let id = p.id.clone();
        h_flex()
            .id(ElementId::Name(format!("printing-{}", p.id).into()))
            .gap_2()
            .px_2()
            .py_1()
            .rounded(theme.radius)
            .text_sm()
            .when(current, |s| s.bg(theme.secondary))
            .hover(|s| s.bg(theme.secondary_hover))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.show(&id, cx);
                cx.emit(DetailEvent::Opened(id.clone()));
            }))
            .child(
                div()
                    .w(px(56.))
                    .font_family(theme.mono_font_family.clone())
                    .child(p.set_code.to_uppercase()),
            )
            .child(div().flex_1().child(format!("#{}", p.collector_number)))
            .child(
                div()
                    .text_color(theme.muted_foreground)
                    .child(title_case(&p.rarity)),
            )
            .into_any_element()
    }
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
    render_face(
        &face.name,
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

fn render_face(
    name: &str,
    mana_cost: Option<&str>,
    type_line: Option<&str>,
    oracle_text: Option<&str>,
    stats: Option<String>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    v_flex()
        .gap_1()
        .child(
            h_flex()
                .justify_between()
                .items_start()
                .gap_2()
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(name.to_string()),
                )
                .children(mana_cost.filter(|c| !c.is_empty()).map(|cost| {
                    div()
                        .pt_1()
                        .font_family(theme.mono_font_family.clone())
                        .text_sm()
                        .child(cost.to_string())
                })),
        )
        .children(type_line.map(|t| {
            div()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(t.to_string())
        }))
        .children(oracle_text.filter(|t| !t.is_empty()).map(|text| {
            v_flex()
                .pt_1()
                .gap_1()
                .text_sm()
                .children(text.lines().map(|line| div().child(line.to_string())))
        }))
        .children(stats.map(|s| {
            div()
                .pt_1()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(s)
        }))
        .into_any_element()
}

fn render_printing_info(card: &CardDetail, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let prices = [
        card.prices.usd.map(|p| format!("${p:.2}")),
        card.prices.usd_foil.map(|p| format!("${p:.2} foil")),
        card.prices.eur.map(|p| format!("€{p:.2}")),
        card.prices.tix.map(|p| format!("{p:.2} tix")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();

    v_flex()
        .gap_1()
        .text_sm()
        .child(section_title("Printing", cx))
        .child(format!(
            "{} ({}) #{} · {}",
            card.set_name,
            card.set_code.to_uppercase(),
            card.collector_number,
            title_case(&card.rarity)
        ))
        .children(card.artist.as_ref().map(|a| {
            div()
                .text_color(theme.muted_foreground)
                .child(format!("Illustrated by {a}"))
        }))
        .child(
            div()
                .text_color(theme.muted_foreground)
                .child(format!("Released {}", card.released_at)),
        )
        .child(if prices.is_empty() {
            div()
                .text_color(theme.muted_foreground)
                .child("No price data")
        } else {
            div().child(prices.join(" · "))
        })
        .into_any_element()
}

fn render_legalities(card: &CardDetail, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let items = format::MAIN.iter().map(|&key| {
        let label = format::display_name(key).unwrap_or(key);
        let status = card
            .legalities
            .iter()
            .find(|(k, _)| *k == key)
            .map_or(Status::NotLegal, |(_, s)| *s);
        let (text, bg, fg) = match status {
            Status::Legal => ("Legal", theme.success, theme.success_foreground),
            Status::Banned => ("Banned", theme.danger, theme.danger_foreground),
            Status::Restricted => ("Restricted", theme.warning, theme.warning_foreground),
            Status::NotLegal => ("Not legal", theme.muted, theme.muted_foreground),
        };
        h_flex()
            .w(px((PANEL_WIDTH - 2. * PADDING - 24.) / 2.))
            .gap_2()
            .text_xs()
            .child(
                div()
                    .w(px(72.))
                    .px_1()
                    .rounded(px(4.))
                    .bg(bg)
                    .text_color(fg)
                    .flex()
                    .justify_center()
                    .child(text),
            )
            .child(label.to_string())
    });
    v_flex()
        .gap_1()
        .child(section_title("Legality", cx))
        .child(h_flex().flex_wrap().gap_y_1().gap_x_2().children(items))
        .into_any_element()
}

fn section_title(title: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    div()
        .pt_2()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(title.into())
}

fn title_case(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

impl Render for CardDetailView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let header = h_flex()
            .justify_end()
            .px(px(PADDING))
            .py_2()
            .border_b_1()
            .border_color(theme.border)
            .child(
                Button::new("close-detail")
                    .small()
                    .ghost()
                    .label("Close")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(DetailEvent::Close))),
            );

        let body = match &self.state {
            State::Loading => message("Loading…", cx),
            State::NotFound => message("This card isn't in the catalog.", cx),
            State::Failed(e) => message(format!("Couldn't load this card: {e}"), cx),
            State::Loaded(_) => list(
                self.list.clone(),
                cx.processor(|this, ix, _, cx| this.render_item(ix, cx)),
            )
            .size_full()
            .into_any_element(),
        };

        v_flex()
            .w(px(PANEL_WIDTH))
            .h_full()
            .flex_none()
            .border_l_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(body)
                    .vertical_scrollbar(&self.list),
            )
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

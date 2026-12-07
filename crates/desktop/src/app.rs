//! The main window's root view: search bar on top, results grid below, and
//! the card detail panel on the right when a card is open.

use gpui_kit::component::{ActiveTheme as _, Theme, h_flex, v_flex};
use gpui_kit::{
    AppContext as _, Context, Entity, FontWeight, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, Window, div, px,
};

use crate::card_detail::{CardDetailView, DetailEvent, PANEL_WIDTH};
use crate::card_grid::{CardGrid, GridEvent};
use crate::catalog::{Catalog, OpenError};
use crate::image_cache::LruImageCache;
use crate::search_view::{SearchEvent, SearchView};

/// Decoded images kept in memory: a screenful of grid rows plus the detail
/// panel, with room to scroll back without re-decoding.
const DECODED_IMAGES: usize = 160;

/// What to show at launch (from the command line).
#[derive(Default)]
pub struct Startup {
    pub query: Option<String>,
    pub card: Option<String>,
}

pub struct MooliganApp {
    content: Content,
    _subscriptions: Vec<Subscription>,
}

enum Content {
    Ready(Box<Ready>),
    NoCatalog(OpenError),
}

struct Ready {
    catalog: Catalog,
    decoded: Entity<LruImageCache>,
    search: Entity<SearchView>,
    grid: Entity<CardGrid>,
    detail: Option<Entity<CardDetailView>>,
}

impl MooliganApp {
    pub fn new(
        catalog: Result<Catalog, OpenError>,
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
                let grid = cx.new(|cx| CardGrid::new(decoded.clone(), cx));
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
                    GridEvent::Open(card) => this.open_card(&card.id, cx),
                }));
                Content::Ready(Box::new(Ready {
                    catalog,
                    decoded,
                    search,
                    grid,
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
        if let Some(id) = &startup.card {
            this.open_card(id, cx);
        }
        this
    }

    fn ready(&mut self) -> Option<&mut Ready> {
        match &mut self.content {
            Content::Ready(ready) => Some(ready),
            Content::NoCatalog(_) => None,
        }
    }

    fn open_card(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(ready) = self.ready() else { return };
        let detail = match &ready.detail {
            Some(detail) => detail.clone(),
            None => {
                let catalog = ready.catalog.clone();
                let decoded = ready.decoded.clone();
                let detail = cx.new(|cx| CardDetailView::new(catalog, decoded, cx));
                cx.subscribe(&detail, |this, _, event, cx| match event {
                    DetailEvent::Close => this.close_card(cx),
                    DetailEvent::Opened(id) => this.select_in_grid(Some(id.clone()), cx),
                })
                .detach();
                ready.detail = Some(detail.clone());
                detail
            }
        };
        detail.update(cx, |detail, cx| detail.show(id, cx));
        self.select_in_grid(Some(id.to_string()), cx);
        cx.notify();
    }

    fn close_card(&mut self, cx: &mut Context<Self>) {
        if let Some(ready) = self.ready() {
            ready.detail = None;
        }
        self.select_in_grid(None, cx);
        cx.notify();
    }

    fn select_in_grid(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if let Some(ready) = self.ready() {
            ready.grid.update(cx, |grid, cx| grid.set_selected(id, cx));
        }
    }
}

impl Render for MooliganApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = match &self.content {
            Content::Ready(ready) => ready,
            Content::NoCatalog(error) => return no_catalog(error, cx).into_any_element(),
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

        let theme = cx.theme();
        v_flex()
            .size_full()
            .bg(theme.background)
            .child(
                div()
                    .px_4()
                    .pt_3()
                    .pb_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(ready.search.clone()),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(div().flex_1().min_w_0().h_full().child(ready.grid.clone()))
                    .children(ready.detail.clone()),
            )
            .into_any_element()
    }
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
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_3()
        .bg(theme.background)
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
        ))
}

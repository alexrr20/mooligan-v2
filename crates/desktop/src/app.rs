//! The main window's root view: a custom title bar holding the search box,
//! the results grid below, and the card detail panel on the right when a
//! card is open.

use gpui_kit::component::{ActiveTheme as _, Theme, TitleBar, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, TitlebarOptions, Window,
    WindowOptions, div, point, px,
};

use crate::card_detail::{CardDetailView, DetailEvent, PANEL_WIDTH};
use crate::card_grid::{CardGrid, GridEvent};
use crate::catalog::{Catalog, OpenError};
use crate::image_cache::LruImageCache;
use crate::search_view::{SearchEvent, SearchView};

/// Decoded images kept in memory: a screenful of grid rows plus the detail
/// panel, with room to scroll back without re-decoding.
const DECODED_IMAGES: usize = 160;

/// Height of the title bar, which doubles as the search toolbar.
const TITLE_BAR_HEIGHT: f32 = 44.;
/// Width of the title bar's side slots (the app name and the search summary).
/// Equal widths keep the search box centered in the window.
const TITLE_BAR_SIDE: f32 = 170.;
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

/// The window's title bar: the app name, `center` (the search box), and
/// `end` (the search summary). It drags the window, zooms it on double click,
/// and draws the window buttons on Windows and Linux.
fn title_bar(center: Option<AnyElement>, end: Option<AnyElement>, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let side = px(TITLE_BAR_SIDE);
    let bar = TitleBar::new().h(px(TITLE_BAR_HEIGHT));
    // Clear the traffic lights, which sit further in than in a stock bar.
    #[cfg(target_os = "macos")]
    let bar = bar.pl(px(TITLE_BAR_HEIGHT - TRAFFIC_LIGHT_SIZE + 60.));
    bar
        .bg(theme.background)
        .border_color(theme.border)
        .child(
            h_flex()
                .w(side)
                .flex_shrink_0()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child("Mooligan"),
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
                .pr_3()
                .children(end),
        )
}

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

        let theme = cx.theme();
        v_flex()
            .size_full()
            .bg(theme.background)
            .child(title_bar(Some(input), Some(summary), cx))
            .children(problem)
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
        .child(title_bar(None, None, cx))
        .child(message)
}

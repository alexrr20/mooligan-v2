//! The search box: debounced search-as-you-type on a background thread, plus
//! its status (result count and time, or the parse error).
//!
//! The view doesn't render itself: the window's title bar hosts the input and
//! the summary, and the error line sits under the title bar when there is one.

use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, h_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, FontWeight, HighlightStyle, IntoElement,
    ParentElement as _, SharedString, Styled as _, StyledText, Subscription, Task, UnderlineStyle,
    Window, div, px,
};
use scrollrack_core::model::CardSummary;

use crate::catalog::{Catalog, RESULT_LIMIT, SearchError, SearchResults};
use crate::query_box;
use crate::user_data::Revision;

const DEBOUNCE: Duration = Duration::from_millis(150);

pub enum SearchEvent {
    /// New results for the current query (empty for a blank query).
    Results(Arc<[CardSummary]>),
    /// Results of the same query as before, from a newer catalog.
    Updated(Arc<[CardSummary]>),
}

enum Status {
    Idle,
    Done {
        count: usize,
        truncated: bool,
        elapsed: Duration,
    },
    ParseError {
        query: SharedString,
        message: SharedString,
        range: Range<usize>,
    },
    Failed(SharedString),
}

pub struct SearchView {
    catalog: Catalog,
    input: Entity<InputState>,
    status: Status,
    searching: bool,
    /// The pending debounce timer; replacing it cancels the previous one.
    debounce: Option<Task<()>>,
    /// The running search; replacing it drops the stale result.
    search: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SearchEvent> for SearchView {}

impl SearchView {
    pub fn new(catalog: Catalog, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = query_box::state("Search by card name or Scryfall syntax", window, cx);
        let subscriptions = vec![
            cx.subscribe_in(&input, window, Self::on_input_event),
            Revision::on_catalog(cx, Self::catalog_changed),
        ];
        input.update(cx, |input, cx| input.focus(window, cx));
        Self {
            catalog,
            input,
            status: Status::Idle,
            searching: false,
            debounce: None,
            search: None,
            _subscriptions: subscriptions,
        }
    }

    /// Replace the query and search right away.
    pub fn set_query(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            query_box::set_query(input, query, window, cx)
        });
        self.debounce = None;
        self.run_search(cx);
    }

    pub fn query(&self, cx: &App) -> SharedString {
        self.input.read(cx).value()
    }

    /// Replace the query as if it was typed: the search waits for a pause.
    pub fn type_query(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            query_box::set_query(input, query, window, cx)
        });
        self.search_soon(cx);
    }

    fn search_soon(&mut self, cx: &mut Context<Self>) {
        self.debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| this.run_search(cx));
        }));
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    fn on_input_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => self.search_soon(cx),
            InputEvent::PressEnter { .. } => {
                self.debounce = None;
                self.run_search(cx);
            }
            InputEvent::Focus | InputEvent::Blur => {}
        }
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value();
        if query.trim().is_empty() {
            self.search = None;
            self.searching = false;
            self.status = Status::Idle;
            cx.emit(SearchEvent::Results(Arc::from([])));
            cx.notify();
            return;
        }

        self.searching = true;
        self.start(query, SearchEvent::Results, cx);
        cx.notify();
    }

    /// Search again, without a sign of it.
    fn catalog_changed(&mut self, cx: &mut Context<Self>) {
        match self.status {
            _ if self.searching => self.run_search(cx),
            Status::Done { .. } | Status::Failed(_) => {
                let query = self.input.read(cx).value();
                self.start(query, SearchEvent::Updated, cx);
            }
            Status::Idle | Status::ParseError { .. } => {}
        }
    }

    fn start(
        &mut self,
        query: SharedString,
        event: fn(Arc<[CardSummary]>) -> SearchEvent,
        cx: &mut Context<Self>,
    ) {
        let catalog = self.catalog.clone();
        let task_query = query.to_string();
        let work = cx.background_spawn(async move { catalog.search(&task_query) });
        // Replacing the previous task cancels it, so an older, slower query can
        // never overwrite the results of a newer one.
        self.search = Some(cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| this.apply(query, result, event, cx));
        }));
    }

    fn apply(
        &mut self,
        query: SharedString,
        result: Result<SearchResults, SearchError>,
        event: fn(Arc<[CardSummary]>) -> SearchEvent,
        cx: &mut Context<Self>,
    ) {
        self.searching = false;
        match result {
            Ok(results) => {
                self.status = Status::Done {
                    count: results.cards.len(),
                    truncated: results.truncated,
                    elapsed: results.elapsed,
                };
                cx.emit(event(results.cards));
            }
            // Keep the previous results on screen while the query is being
            // typed and temporarily invalid.
            Err(SearchError::Parse { message, range }) => {
                self.status = Status::ParseError {
                    query,
                    message: message.into(),
                    range,
                };
            }
            Err(SearchError::Other(message)) => self.status = Status::Failed(message.into()),
        }
        cx.notify();
    }

    /// The search box.
    pub fn render_input(&self) -> impl IntoElement {
        query_box::query_box(&self.input)
    }

    /// A one-line summary of the last search (count and time, or that one is
    /// running), for the title bar.
    pub fn render_summary(&self, cx: &App) -> impl IntoElement {
        let theme = cx.theme();
        let text = match (&self.status, self.searching) {
            (_, true) => Some("Searching…".to_string()),
            (
                Status::Done {
                    count,
                    truncated,
                    elapsed,
                },
                false,
            ) => {
                let count = match (*count, *truncated) {
                    (_, true) => format!("First {RESULT_LIMIT} cards"),
                    (1, false) => "1 card".to_string(),
                    (n, false) => format!("{n} cards"),
                };
                Some(format!("{count} · {} ms", elapsed.as_millis()))
            }
            (Status::ParseError { .. } | Status::Failed(_), false) => {
                return div()
                    .text_xs()
                    .text_color(theme.danger)
                    .child("Invalid query");
            }
            (Status::Idle, false) => None,
        };
        div()
            .text_xs()
            .text_color(theme.muted_foreground)
            .whitespace_nowrap()
            .children(text)
    }

    /// The problem with the current query, if any: the query with the bad
    /// part marked and the parser's message, or why the search failed.
    pub fn render_problem(&self, cx: &App) -> Option<impl IntoElement> {
        let theme = cx.theme();
        let line = h_flex()
            .gap_2()
            .text_xs()
            .text_color(theme.muted_foreground)
            .min_h(px(18.));
        match &self.status {
            Status::Idle | Status::Done { .. } => None,
            Status::Failed(message) => Some(
                line.text_color(theme.danger)
                    .child(format!("Search failed: {message}")),
            ),
            Status::ParseError {
                query,
                message,
                range,
            } => Some(
                line.child(
                    div()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.foreground)
                        .child(highlight_range(query, range.clone(), theme.danger)),
                )
                .child(
                    div()
                        .text_color(theme.danger)
                        .font_weight(FontWeight::MEDIUM)
                        .child(message.clone()),
                ),
            ),
        }
    }
}

/// `query` with the byte range `range` marked as an error. An empty range
/// (e.g. "expected a value" at the end) marks a single trailing space.
fn highlight_range(query: &str, range: Range<usize>, color: gpui_kit::Hsla) -> StyledText {
    let text = format!("{query} ");
    let floor = |mut i: usize| {
        i = i.min(text.len());
        while !text.is_char_boundary(i) {
            i -= 1;
        }
        i
    };
    let start = floor(range.start);
    let mut end = floor(range.end.max(range.start));
    if end == start {
        end = text[start..]
            .char_indices()
            .nth(1)
            .map_or(text.len(), |(i, _)| start + i);
    }
    let style = HighlightStyle {
        background_color: Some(color.opacity(0.18)),
        underline: Some(UnderlineStyle {
            thickness: px(1.),
            color: Some(color),
            wavy: true,
        }),
        ..Default::default()
    };
    StyledText::new(text).with_highlights([(start..end, style)])
}

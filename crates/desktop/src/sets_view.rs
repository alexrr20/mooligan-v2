//! The Sets tab: every set on a timeline, upcoming ones first, with a filter by
//! name or code. Secret Lair drops are on it like sets, unless they're switched
//! off. Clicking a set opens its page ([`crate::set_page`]).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, EventEmitter, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, TestSupportExt as _,
    UniformListScrollHandle, Window, div, px, svg, uniform_list,
};
use scrollrack_core::date;
use scrollrack_core::sets::{self, CardSet, Period};

use crate::catalog::Catalog;
use crate::decks_view::art_key;
use crate::image_cache::{ImageKey, ImageSize, ImageState, ImageStore};
use crate::ui;
use crate::user_data::{Revision, UserData, run, run_in};

/// Section headings are rows too, so every row has this height.
const ROW_HEIGHT: f32 = 40.;
/// Set symbols fit in a square of this size.
const ICON: f32 = 20.;
/// How far a set is shifted right per level below its parent.
const INDENT: f32 = 28.;
/// The setting for whether drops are shown.
const DROPS_SETTING: &str = "sets_drops";

pub enum SetsEvent {
    Open(CardSet),
}

enum State {
    Loading,
    Loaded(Vec<CardSet>),
    Failed(SharedString),
}

#[derive(Clone)]
enum Row {
    Heading { title: SharedString, count: usize },
    Set { set: CardSet, depth: usize },
}

pub struct SetsView {
    catalog: Catalog,
    /// Remembers `drops`, if there is one.
    user: Option<UserData>,
    /// Whether Secret Lair drops are shown.
    drops: bool,
    filter: Entity<InputState>,
    state: State,
    /// The sets that match the filter, laid out.
    rows: Vec<Row>,
    /// The day `rows` was laid out for.
    today: i32,
    load: Option<Task<()>>,
    scroll: UniformListScrollHandle,
    symbols: SetSymbols,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SetsEvent> for SetsView {}

impl SetsView {
    pub fn new(
        catalog: Catalog,
        user: Option<UserData>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let drops = user.as_ref().is_none_or(|user| {
            let [drops] = user.settings([DROPS_SETTING]).unwrap_or_else(|e| {
                eprintln!("can't read whether to show drops: {e}");
                Default::default()
            });
            drops.is_none_or(|drops| drops != "off")
        });
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter by set name or code"));
        let symbols = SetSymbols::new(cx);
        let subscriptions = vec![
            cx.subscribe(&filter, |this: &mut Self, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.layout(cx);
                    this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                }
            }),
            symbols.observe(cx),
            Revision::on_catalog(cx, |this: &mut Self, cx| {
                // Unless it hasn't been shown yet.
                if this.load.is_some() {
                    this.reload(cx);
                }
            }),
        ];
        Self {
            catalog,
            user,
            drops,
            filter,
            state: State::Loading,
            rows: Vec::new(),
            today: date::today(),
            load: None,
            scroll: UniformListScrollHandle::new(),
            symbols,
            _subscriptions: subscriptions,
        }
    }

    /// Call when the tab is shown: focuses the filter and loads the sets
    /// (again), which picks up a refreshed set list and a new day.
    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter
            .update(cx, |filter, cx| filter.focus(window, cx));
        self.reload(cx);
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let catalog = self.catalog.clone();
        self.load = Some(run(
            cx,
            move || catalog.sets_and_drops(),
            |this, result, cx| {
                this.state = match result {
                    Ok(sets) => State::Loaded(sets),
                    Err(e) => State::Failed(e.into()),
                };
                this.layout(cx);
            },
        ));
    }

    fn show_drops(&mut self, show: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.drops == show {
            return;
        }
        self.drops = show;
        self.layout(cx);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        let Some(user) = self.user.clone() else {
            return;
        };
        let value = if show { "on" } else { "off" };
        user.queue_settings([(DROPS_SETTING, value.to_string())]);
        // Not stopped by leaving the tab.
        run_in(
            window,
            cx,
            move || user.save_settings(),
            |_, result, window, cx| {
                if let Err(e) = result {
                    ui::notify_error(e, window, cx);
                }
            },
        )
        .detach();
    }

    fn layout(&mut self, cx: &mut Context<Self>) {
        self.today = date::today();
        self.rows.clear();
        if let State::Loaded(sets) = &self.state {
            let query = self.filter.read(cx).value();
            let matching = (sets.iter())
                .filter(|s| (self.drops || !s.is_drop) && s.matches(&query))
                .cloned()
                .collect();
            for section in sets::timeline(matching, self.today) {
                self.rows.push(Row::Heading {
                    title: match section.period {
                        Period::Upcoming => "Upcoming".into(),
                        Period::Year(year) => year.to_string().into(),
                    },
                    count: section.sets.len(),
                });
                self.rows.extend(
                    section
                        .sets
                        .into_iter()
                        .map(|(set, depth)| Row::Set { set, depth }),
                );
            }
        }
        cx.notify();
    }

    fn render_rows(
        &mut self,
        range: std::ops::Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let len = self.rows.len();
        let rows = self.rows[range.start.min(len)..range.end.min(len)].to_vec();
        rows.into_iter()
            .map(|row| match row {
                Row::Heading { title, count } => heading(title, count, cx),
                Row::Set { set, depth } => self.render_set(set, depth, cx),
            })
            .collect()
    }

    fn render_set(&mut self, set: CardSet, depth: usize, cx: &mut Context<Self>) -> AnyElement {
        let color = if depth == 0 {
            cx.theme().foreground
        } else {
            cx.theme().muted_foreground
        };
        let symbol = self.symbols.render(&set, ICON, color, cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let upcoming = set.is_upcoming(self.today);
        let mut cards = ui::plural(set.card_count, "card", "cards");
        if upcoming {
            cards.push_str(" so far");
        }
        let date = match set.release_day() {
            Some(day) => ui::date(day),
            None => "No date yet".to_string(),
        };
        let open = set.clone();
        // Drops share their code.
        let id = if set.is_drop {
            format!("drop-{}", set.name)
        } else {
            format!("set-{}", set.code)
        };
        h_flex()
            .id(ElementId::Name(id.into()))
            .w_full()
            .h(px(ROW_HEIGHT))
            .pl(px(20. + INDENT * depth as f32))
            .pr_5()
            .gap_3()
            .text_xs()
            .text_color(muted)
            .border_b_1()
            .border_color(theme.border.opacity(0.6))
            .hover(|s| s.bg(theme.secondary_hover))
            .cursor_pointer()
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(SetsEvent::Open(open.clone()))))
            .test_support()
            .child(symbol)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(theme.foreground)
                            .font_weight(if depth == 0 {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .child(set.name.clone()),
                    )
                    .child(div().flex_none().child(set.code.to_uppercase())),
            )
            .children(countdown(&set, self.today, cx))
            .child(
                div()
                    .w(px(130.))
                    .flex_none()
                    .truncate()
                    .child(type_label(&set)),
            )
            .child(div().w(px(100.)).flex_none().text_right().child(cards))
            .child(div().w(px(90.)).flex_none().text_right().child(date))
            .into_any_element()
    }
}

impl Render for SetsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (total, drops) = match &self.state {
            State::Loaded(sets) => {
                let drops = sets.iter().filter(|s| s.is_drop).count();
                let hidden = if self.drops { 0 } else { drops };
                (ui::count((sets.len() - hidden) as u64), drops)
            }
            _ => (String::new(), 0),
        };
        // Nothing to switch without any.
        let switch = (drops > 0).then(|| {
            Switch::new("sets-drops")
                .label("Secret Lair drops")
                .checked(self.drops)
                .on_click(cx.listener(|this, show: &bool, window, cx| {
                    this.show_drops(*show, window, cx);
                }))
        });
        let header = h_flex()
            .px_5()
            .pt_4()
            .pb_3()
            .gap_3()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Sets"),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(total),
            )
            .child(div().flex_1())
            .children(switch)
            .child(
                div()
                    .w(px(280.))
                    .child(ui::text_box(&self.filter).cleanable(true)),
            );
        let body = match &self.state {
            State::Loading => message("Loading sets…", cx),
            State::Failed(e) => message(format!("Couldn't load the sets: {e}"), cx),
            State::Loaded(sets) if sets.is_empty() => message(
                "The catalog has no set list yet. Update the card data in Settings to get it.",
                cx,
            ),
            State::Loaded(sets) if self.rows.is_empty() => {
                let query = self.filter.read(cx).value();
                let hidden = !self.drops && sets.iter().any(|s| s.is_drop && s.matches(&query));
                let text = if hidden {
                    "Only Secret Lair drops match this filter, and they're switched off."
                } else {
                    "No sets match this filter."
                };
                message(text, cx)
            }
            State::Loaded(_) => div()
                .flex_1()
                .min_h_0()
                .relative()
                .child(
                    uniform_list(
                        "set-rows",
                        self.rows.len(),
                        cx.processor(|this, range, _, cx| this.render_rows(range, cx)),
                    )
                    .track_scroll(&self.scroll)
                    .size_full(),
                )
                .vertical_scrollbar(&self.scroll)
                .into_any_element(),
        };
        v_flex().size_full().child(header).child(body)
    }
}

/// A set's type for people, noting sets that aren't printed.
pub fn type_label(set: &CardSet) -> String {
    let mut label = set.type_label();
    // "Alchemy" already says it.
    if set.digital && set.set_type != "alchemy" {
        label.push_str(" · Digital");
    }
    label
}

/// How far off the release is, for a dated upcoming set.
pub fn days_left(set: &CardSet, today: i32) -> Option<String> {
    match set.release_day()? - today {
        ..=0 => None,
        1 => Some("Tomorrow".to_string()),
        days => Some(format!("In {days} days")),
    }
}

/// [`days_left`] as a badge.
pub fn countdown(set: &CardSet, today: i32, cx: &App) -> Option<impl IntoElement + use<>> {
    let theme = cx.theme();
    let text = days_left(set, today)?;
    Some(
        div()
            .flex_none()
            .px(px(6.))
            .rounded(px(4.))
            .text_xs()
            .bg(theme.info.opacity(0.14))
            .text_color(theme.info)
            .child(text),
    )
}

/// Draws set symbols, downloading them on demand.
pub struct SetSymbols {
    images: Entity<ImageStore>,
    /// Width over height of each symbol drawn so far.
    aspects: HashMap<Arc<Path>, f32>,
}

impl SetSymbols {
    pub fn new(cx: &App) -> Self {
        Self {
            images: ImageStore::global(cx),
            aspects: HashMap::new(),
        }
    }

    /// Re-render the view when a symbol arrives.
    pub fn observe<V: 'static>(&self, cx: &mut Context<V>) -> Subscription {
        cx.observe(&self.images, |_, _, cx| cx.notify())
    }

    /// The set's symbol, fitted in a square of `size`; blank until it's
    /// downloaded.
    pub fn render(&mut self, set: &CardSet, size: f32, color: Hsla, cx: &mut App) -> AnyElement {
        let path = set.icon_svg_uri.as_deref().and_then(|url| {
            let key = ImageKey::new(&art_key(url), 0, ImageSize::SetIcon);
            match self.images.update(cx, |store, _| store.request(&key, url)) {
                ImageState::Ready(path) => Some(path),
                ImageState::Loading | ImageState::Unavailable => None,
            }
        });
        let symbol = path.map(|path| {
            let aspect = *self.aspects.entry(path.clone()).or_insert_with(|| {
                std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|svg| ui::svg_aspect(&svg))
                    .unwrap_or(1.)
            });
            // `svg()` scales to the element's width whatever its height, so
            // a tall symbol needs a narrower element.
            svg()
                .external_path(path.to_string_lossy().into_owned())
                .w(px(size * aspect.min(1.)))
                .h_full()
                .text_color(color)
        });
        h_flex()
            .size(px(size))
            .flex_none()
            .justify_center()
            .children(symbol)
            .into_any_element()
    }
}

fn heading(title: SharedString, count: usize, cx: &App) -> AnyElement {
    let theme = cx.theme();
    h_flex()
        .w_full()
        .h(px(ROW_HEIGHT))
        .px_5()
        .pb_1()
        .gap_2()
        .items_end()
        .border_b_1()
        .border_color(theme.border)
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(count.to_string()),
        )
        .into_any_element()
}

pub fn message(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    div()
        .p_5()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(Label::new(text))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use crate::ui::svg_aspect as aspect;

    #[test]
    fn svg_aspect() {
        assert_eq!(aspect(r#"<svg viewBox="0 0 50 100"><path/>"#), Some(0.5));
        assert_eq!(aspect("<svg viewBox='0,0, 30,10'>"), Some(3.));
        for bad in [
            "",
            "<svg>",
            r#"<svg viewBox="0 0 5">"#,
            r#"<svg viewBox="0 0 5 0">"#,
        ] {
            assert_eq!(aspect(bad), None, "{bad}");
        }
    }
}

//! The Collection tab: totals, a filter box (search syntax), sort and paging
//! over the owned cards, with +/− per entry, import and export.
//!
//! The same view shows a friend's shared collection in the Friends tab
//! ([`Source::Friend`]): read-only, without the editing controls.

use std::time::Duration;

use gpui_kit::component::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, h_flex, label::Label, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, TestSupportExt as _,
    UniformListScrollHandle, Window, div, img, px, uniform_list,
};
use mooligan_core::collection::{CollectionEntry, ListOptions, Slot, Sort};
use mooligan_core::decklist::Style;
use mooligan_core::model::Finish;

use crate::card_grid::CARD_ASPECT;
use crate::dialogs::{self, ImportTarget};
use crate::friends::Friends;
use crate::image_cache::{ImageKey, ImageSize, ImageState, ImageStore, LruImageCache};
use crate::mana;
use crate::ui;
use crate::user_data::{CollectionView as Data, Revision, UserData, run, run_in};

const DEBOUNCE: Duration = Duration::from_millis(200);
const PAGE_SIZE: usize = 100;
const ROW_HEIGHT: f32 = 60.;
const THUMB_WIDTH: f32 = 38.;

const SORTS: [(Sort, &str); 4] = [
    (Sort::Name, "Name"),
    (Sort::Updated, "Recently changed"),
    (Sort::Value, "Value"),
    (Sort::Set, "Set"),
];

pub enum CollectionEvent {
    OpenCard(String),
}

/// Whose collection is shown.
pub enum Source {
    /// The user's own, which they can change.
    Own,
    /// A friend's local copy, read-only.
    Friend {
        friends: Entity<Friends>,
        id: String,
        username: String,
    },
}

enum State {
    Loading,
    Loaded(Box<Data>),
    Failed(SharedString),
}

pub struct CollectionView {
    user: UserData,
    source: Source,
    filter: Entity<InputState>,
    sort: Sort,
    offset: usize,
    state: State,
    /// Why the current filter is invalid; the last good page stays shown.
    filter_error: Option<SharedString>,
    revision: u64,
    load: Option<Task<()>>,
    debounce: Option<Task<()>>,
    selected: Option<String>,
    scroll: UniformListScrollHandle,
    images: Entity<ImageStore>,
    decoded: Entity<LruImageCache>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<CollectionEvent> for CollectionView {}

impl CollectionView {
    pub fn new(
        user: UserData,
        source: Source,
        decoded: Entity<LruImageCache>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Filter with search syntax, e.g. t:creature c:g r:mythic")
        });
        let images = ImageStore::global(cx);
        let mut subscriptions = vec![
            cx.subscribe_in(&filter, window, Self::on_filter_event),
            cx.observe(&images, |_, _, cx| cx.notify()),
        ];
        let revision = match &source {
            Source::Own => {
                subscriptions.push(cx.observe(
                    &Revision::global(cx),
                    |this: &mut Self, revision, cx| {
                        let collection = revision.read(cx).collection;
                        if collection != this.revision {
                            this.revision = collection;
                            this.reload(cx);
                        }
                    },
                ));
                Revision::current(cx).collection
            }
            Source::Friend { friends, .. } => {
                subscriptions.push(cx.observe(friends, |this: &mut Self, friends, cx| {
                    let revision = friends.read(cx).revision();
                    if revision != this.revision {
                        this.revision = revision;
                        this.reload(cx);
                    }
                }));
                friends.read(cx).revision()
            }
        };
        let mut this = Self {
            user,
            source,
            filter,
            sort: Sort::Name,
            offset: 0,
            state: State::Loading,
            filter_error: None,
            revision,
            load: None,
            debounce: None,
            selected: None,
            scroll: UniformListScrollHandle::new(),
            images,
            decoded,
            _subscriptions: subscriptions,
        };
        this.reload(cx);
        this
    }

    /// The friend shown is called `name` now.
    pub fn set_username(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Source::Friend { username, .. } = &mut self.source
            && username != name
        {
            *username = name.to_string();
            cx.notify();
        }
    }

    pub fn set_selected(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.selected = id;
        cx.notify();
    }

    #[cfg(test)]
    pub fn filter_box(&self) -> Entity<InputState> {
        self.filter.clone()
    }

    /// The names of the cards listed, in order.
    #[cfg(test)]
    pub fn names(&self) -> Vec<String> {
        match &self.state {
            State::Loaded(data) => (data.page.entries.iter())
                .map(|e| e.card.as_ref().map_or(String::new(), |c| c.name.clone()))
                .collect(),
            _ => Vec::new(),
        }
    }

    fn editable(&self) -> bool {
        matches!(self.source, Source::Own)
    }

    /// Ids of elements in this view, apart from the user's own collection's.
    fn element_id(&self, name: &str) -> ElementId {
        match self.source {
            Source::Own => ElementId::Name(format!("collection-{name}").into()),
            Source::Friend { .. } => ElementId::Name(format!("friend-collection-{name}").into()),
        }
    }

    fn on_filter_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self.debounce = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(DEBOUNCE).await;
                    let _ = this.update(cx, |this, cx| {
                        this.offset = 0;
                        this.reload(cx);
                    });
                }));
            }
            InputEvent::PressEnter { .. } => {
                self.debounce = None;
                self.offset = 0;
                self.reload(cx);
            }
            InputEvent::Focus | InputEvent::Blur => {}
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let opts = ListOptions {
            query: self.filter.read(cx).value().to_string(),
            sort: self.sort,
            limit: PAGE_SIZE,
            offset: self.offset,
        };
        let user = self.user.clone();
        let friend = match &self.source {
            Source::Own => None,
            Source::Friend { id, .. } => Some(id.clone()),
        };
        self.load = Some(run(
            cx,
            move || match friend {
                None => user.collection(&opts),
                Some(id) => user.friend_collection(&id, &opts),
            },
            |this, result, cx| {
                match result {
                    Ok(data) => {
                        this.filter_error = None;
                        // The page may be past the end after removals.
                        if data.page.entries.is_empty() && this.offset > 0 && data.page.total > 0 {
                            this.offset = (data.page.total - 1) / PAGE_SIZE * PAGE_SIZE;
                            this.reload(cx);
                            return;
                        }
                        this.state = State::Loaded(Box::new(data));
                    }
                    Err(e) if e.starts_with("invalid query") => this.filter_error = Some(e.into()),
                    Err(e) => this.state = State::Failed(e.into()),
                }
                cx.notify();
            },
        ));
    }

    fn set_sort(&mut self, sort: Sort, cx: &mut Context<Self>) {
        self.sort = sort;
        self.offset = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.reload(cx);
    }

    fn page(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.offset = if forward {
            self.offset + PAGE_SIZE
        } else {
            self.offset.saturating_sub(PAGE_SIZE)
        };
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.reload(cx);
    }

    fn change(
        &mut self,
        entry: &CollectionEntry,
        delta: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let slot = Slot {
            card_id: entry.card_id.clone(),
            finish: entry.finish,
            condition: entry.condition,
            lang: Some(entry.lang.clone()),
        };
        let user = self.user.clone();
        run_in(
            window,
            cx,
            move || user.collection_add(&slot, delta),
            |_, result, window, cx| {
                Revision::collection_changed(cx);
                if let Err(e) = result {
                    ui::notify_error(e, window, cx);
                }
            },
        )
        .detach();
    }

    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        dialogs::open_import(
            self.user.clone(),
            ImportTarget::Collection,
            window,
            cx,
            |_, _, _| {},
        );
    }

    fn export(&mut self, style: Style, window: &mut Window, cx: &mut Context<Self>) {
        let user = self.user.clone();
        run_in(
            window,
            cx,
            move || user.export_collection(style),
            move |_, result, window, cx| match result {
                Ok(exported) => {
                    let what = match style {
                        Style::Arena => "your collection (Arena format)",
                        Style::Mtgo => "your collection (MTGO format)",
                    };
                    ui::copy_to_clipboard(exported.text, what, window, cx);
                }
                Err(e) => ui::notify_error(e, window, cx),
            },
        )
        .detach();
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let stats = match &self.state {
            State::Loaded(data) => {
                let s = &data.stats;
                format!(
                    "{} · {} · {}",
                    ui::plural(s.cards, "card", "cards"),
                    ui::plural(s.copies, "copy", "copies"),
                    ui::usd(s.value_usd)
                )
            }
            _ => String::new(),
        };
        let title: SharedString = match &self.source {
            Source::Own => "Collection".into(),
            Source::Friend { username, .. } => format!("{username}'s collection").into(),
        };
        let editable = self.editable();
        let this = cx.entity().downgrade();
        let export = Button::new("collection-export")
            .outline()
            .small()
            .icon(IconName::Copy)
            .label("Export")
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                let item = |label: &'static str, style: Style| {
                    let this = this.clone();
                    PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        let _ = this.update(cx, |this, cx| this.export(style, window, cx));
                    })
                };
                menu.item(item("Copy as Arena list", Style::Arena))
                    .item(item("Copy as MTGO list", Style::Mtgo))
            });
        h_flex()
            .px_5()
            .pt_4()
            .pb_3()
            .gap_3()
            .items_center()
            .child(
                Label::new(title)
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .truncate(),
            )
            .child(
                Label::new(stats)
                    .flex_none()
                    .text_sm()
                    .text_color(theme.muted_foreground),
            )
            .child(div().flex_1())
            .when(editable, |header| {
                header
                    .child(
                        Button::new("collection-import")
                            .outline()
                            .small()
                            .label("Import…")
                            .on_click(cx.listener(|this, _, window, cx| this.import(window, cx))),
                    )
                    .child(export)
            })
            .into_any_element()
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let sort = self.sort;
        let sort_label = SORTS
            .iter()
            .find(|(s, _)| *s == sort)
            .map_or("Name", |(_, l)| l);
        let this = cx.entity().downgrade();
        let sort_button = Button::new(self.element_id("sort"))
            .outline()
            .small()
            .label(format!("Sort: {sort_label}"))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for (s, label) in SORTS {
                    let this = this.clone();
                    menu = menu.item(PopupMenuItem::new(label).checked(s == sort).on_click(
                        move |_, _, cx| {
                            let _ = this.update(cx, |this, cx| this.set_sort(s, cx));
                        },
                    ));
                }
                menu
            });
        let total = match &self.state {
            State::Loaded(data) => data.page.total,
            _ => 0,
        };
        let shown = match &self.state {
            State::Loaded(data) => data.page.entries.len(),
            _ => 0,
        };
        let range = if total == 0 {
            "No entries".to_string()
        } else {
            format!(
                "{}–{} of {}",
                ui::count(self.offset as u64 + 1),
                ui::count((self.offset + shown) as u64),
                ui::count(total as u64)
            )
        };
        h_flex()
            .px_5()
            .pb_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex_1()
                    .max_w(px(520.))
                    .child(Input::new(&self.filter).small().cleanable(true)),
            )
            .child(sort_button)
            .child(div().flex_1())
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(range),
            )
            .child(
                ui::icon_button(self.element_id("prev"), IconName::ChevronLeft)
                    .disabled(self.offset == 0)
                    .on_click(cx.listener(|this, _, _, cx| this.page(false, cx))),
            )
            .child(
                ui::icon_button(self.element_id("next"), IconName::ChevronRight)
                    .disabled(self.offset + shown >= total)
                    .on_click(cx.listener(|this, _, _, cx| this.page(true, cx))),
            )
            .into_any_element()
    }

    fn render_rows(
        &mut self,
        range: std::ops::Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let State::Loaded(data) = &self.state else {
            return Vec::new();
        };
        let entries: Vec<CollectionEntry> = data.page.entries
            [range.start.min(data.page.entries.len())..range.end.min(data.page.entries.len())]
            .to_vec();
        entries.iter().map(|e| self.render_row(e, cx)).collect()
    }

    fn render_row(&mut self, entry: &CollectionEntry, cx: &mut Context<Self>) -> AnyElement {
        let thumb_h = px(THUMB_WIDTH) * CARD_ASPECT;
        let image = entry.card.as_ref().and_then(|c| {
            let url = c.image_normal.as_deref()?;
            let key = ImageKey::new(&c.id, 0, ImageSize::Normal);
            Some(self.images.update(cx, |store, _| store.request(&key, url)))
        });
        let theme = cx.theme();
        let picture = match image {
            Some(ImageState::Ready(path)) => Some(
                img(path)
                    .image_cache(&self.decoded)
                    .absolute()
                    .inset_0()
                    .size_full()
                    .rounded(px(3.)),
            ),
            _ => None,
        };
        let (name, set_line, cost) = match &entry.card {
            Some(c) => (
                c.name.clone(),
                format!(
                    "{} · {} #{}",
                    c.set_name,
                    c.set_code.to_uppercase(),
                    c.collector_number
                ),
                c.mana_cost.clone(),
            ),
            None => ("Unknown printing".to_string(), entry.card_id.clone(), None),
        };
        let unit = entry.unit_usd();
        let selected = self.selected.as_deref() == Some(entry.card_id.as_str());
        let open_id = entry.card_id.clone();
        let (dec, inc) = (entry.clone(), entry.clone());
        let row_id = entry.id.clone();
        let editable = self.editable();
        let tag = |text: String, fg: gpui_kit::Hsla, bg: gpui_kit::Hsla| {
            div()
                .px(px(6.))
                .rounded(px(4.))
                .text_xs()
                .bg(bg)
                .text_color(fg)
                .child(text)
        };
        let finish = match entry.finish {
            Finish::Nonfoil => None,
            Finish::Foil => Some(tag("Foil".into(), theme.info, theme.info.opacity(0.14))),
            Finish::Etched => Some(tag("Etched".into(), theme.info, theme.info.opacity(0.14))),
        };
        h_flex()
            .id(self.element_id(&format!("entry-{row_id}")))
            .w_full()
            .h(px(ROW_HEIGHT))
            .px_5()
            .gap_3()
            .border_b_1()
            .border_color(theme.border.opacity(0.6))
            .when(selected, |s| s.bg(theme.secondary))
            .hover(|s| s.bg(theme.secondary_hover))
            .cursor_pointer()
            .on_click(
                cx.listener(move |_, _, _, cx| cx.emit(CollectionEvent::OpenCard(open_id.clone()))),
            )
            .child(
                div()
                    .relative()
                    .w(px(THUMB_WIDTH))
                    .h(thumb_h)
                    .flex_none()
                    .rounded(px(3.))
                    .bg(theme.muted)
                    .children(picture),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate()
                                    .child(name),
                            )
                            .children(
                                cost.filter(|c| !c.is_empty())
                                    .map(|c| mana::mana_cost(&c, cx)),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(set_line),
                    ),
            )
            .child(
                h_flex()
                    .w(px(150.))
                    .flex_none()
                    .gap_1()
                    .children(finish)
                    .child(tag(
                        entry.condition.label().into(),
                        theme.muted_foreground,
                        theme.muted,
                    ))
                    .when(entry.lang != "en", |s| {
                        s.child(tag(
                            entry.lang.to_uppercase(),
                            theme.muted_foreground,
                            theme.muted,
                        ))
                    }),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_1()
                    .items_center()
                    .when(editable, |s| {
                        s.child(
                            ui::icon_button(
                                ElementId::Name(format!("entry-dec-{row_id}").into()),
                                IconName::Minus,
                            )
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.change(&dec, -1, window, cx)
                                },
                            )),
                        )
                    })
                    .child(
                        div()
                            .w(px(28.))
                            .text_center()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(if editable {
                                entry.quantity.to_string()
                            } else {
                                format!("×{}", entry.quantity)
                            }),
                    )
                    .when(editable, |s| {
                        s.child(
                            ui::icon_button(
                                ElementId::Name(format!("entry-inc-{row_id}").into()),
                                IconName::Plus,
                            )
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.change(&inc, 1, window, cx)
                                },
                            )),
                        )
                    }),
            )
            .child(
                v_flex()
                    .w(px(84.))
                    .flex_none()
                    .items_end()
                    .child(div().text_sm().child(unit.map_or("—".to_string(), |u| {
                        ui::usd(u * f64::from(entry.quantity))
                    })))
                    .when(entry.quantity > 1, |s| {
                        s.child(
                            div().text_xs().text_color(theme.muted_foreground).child(
                                unit.map_or(String::new(), |u| format!("{} each", ui::usd(u))),
                            ),
                        )
                    }),
            )
            .test_support()
            .into_any_element()
    }
}

impl Render for CollectionView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let problem = self.filter_error.clone().map(|e| {
            div()
                .px_5()
                .py_1()
                .text_xs()
                .text_color(theme.danger)
                .border_b_1()
                .border_color(theme.border)
                .child(e)
        });
        let own = self.editable();
        let (empty_title, empty_text): (SharedString, &str) = match &self.source {
            Source::Own => (
                "Your collection is empty".into(),
                "Import a card list, or add cards from any card's detail panel.",
            ),
            Source::Friend { username, .. } => (
                format!("{username}'s collection is empty").into(),
                "Cards they add show up here.",
            ),
        };
        let body: AnyElement = match &self.state {
            State::Loading if own => message("Loading your collection…", cx),
            State::Loading => message("Loading…", cx),
            State::Failed(e) => message(format!("Couldn't load the collection: {e}"), cx),
            State::Loaded(data) if data.page.total == 0 && data.stats.copies == 0 => v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(empty_title),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(empty_text),
                )
                .into_any_element(),
            State::Loaded(data) if data.page.entries.is_empty() && own => {
                message("No cards in your collection match this filter.", cx)
            }
            State::Loaded(data) if data.page.entries.is_empty() => {
                message("No cards in this collection match this filter.", cx)
            }
            State::Loaded(data) => {
                let count = data.page.entries.len();
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(
                        uniform_list(
                            self.element_id("rows"),
                            count,
                            cx.processor(|this, range, _, cx| this.render_rows(range, cx)),
                        )
                        .track_scroll(&self.scroll)
                        .size_full(),
                    )
                    .vertical_scrollbar(&self.scroll)
                    .into_any_element()
            }
        };
        v_flex()
            .size_full()
            .child(self.render_header(cx))
            .child(self.render_toolbar(cx))
            .children(problem)
            .child(body)
    }
}

fn message(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    div()
        .p_5()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
        .into_any_element()
}

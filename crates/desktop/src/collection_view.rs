//! The Collection tab: totals, a filter box (search syntax), sort and paging
//! over the owned cards, with +/− per entry, import and export. The same for
//! each group (binder, wishlist…), picked from a strip of chips: +/− change
//! what's in the group there, and leave the collection alone.
//!
//! The same view shows a friend's shared collection in the Friends tab
//! ([`Source::Friend`]) and its groups: read-only, without the editing
//! controls.

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, h_flex, label::Label, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Role, ScrollStrategy,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    TestSupportExt as _, UniformListScrollHandle, Window, div, img, px, uniform_list,
};
use mooligan_core::collection::{CollectionEntry, ListOptions, Slot, Sort};
use mooligan_core::decklist::Style;
use mooligan_core::groups::{Added, Group, GroupSummary, Kind};
use mooligan_core::model::Finish;

use crate::card_grid::CARD_ASPECT;
use crate::dialogs::{self, ImportTarget};
use crate::friends::Friends;
use crate::image_cache::{ImageKey, ImageSize, ImageState, ImageStore, LruImageCache};
use crate::mana;
use crate::preferences::{self, Preferences};
use crate::ui;
use crate::user_data::{CollectionView as Data, Groups, Revision, UserData, run, run_in, write_in};

const DEBOUNCE: Duration = Duration::from_millis(200);
const PAGE_SIZE: usize = 100;
const ROW_HEIGHT: f32 = 60.;
const THUMB_WIDTH: f32 = 38.;
/// The strip of groups scrolls past this height (three lines of them).
const GROUPS_HEIGHT: f32 = 92.;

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
    Loaded(Box<Page>),
    Failed(SharedString),
}

struct Page {
    data: Data,
    /// The filter it's a page of.
    query: String,
    /// The group it's a page of; the whole collection without one.
    group: Option<Group>,
    /// Those of the piles listed. For a friend's collection, only which groups
    /// they have.
    groups: Groups,
}

/// What goes in a group being made.
#[derive(Clone)]
enum Cards {
    None,
    /// Copies of a pile: as many as go in a group of the kind picked.
    Pile {
        slot: Slot,
        owned: i32,
        wanted: i32,
    },
    /// All that match a filter, in the collection or a group.
    Matching {
        from: Option<String>,
        query: String,
    },
}

pub struct CollectionView {
    user: UserData,
    source: Source,
    /// The group picked. The page shown is still the one before until the
    /// group's is loaded.
    group: Option<String>,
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
            preferences::on_marketplace(cx, |this: &mut Self, cx| this.reload(cx)),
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
            group: None,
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
            State::Loaded(page) => (page.data.page.entries.iter())
                .map(|e| e.card.as_ref().map_or(String::new(), |c| c.name.clone()))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The groups, in order, with their copies.
    #[cfg(test)]
    pub fn groups(&self) -> Vec<(String, u32)> {
        match &self.state {
            State::Loaded(page) => (page.groups.all.iter())
                .map(|g| (g.group.name.clone(), g.copies))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The name of the group shown.
    #[cfg(test)]
    pub fn shown_group(&self) -> Option<String> {
        self.shown().map(|g| g.name.clone())
    }

    /// The group whose page is shown.
    fn shown(&self) -> Option<&Group> {
        match &self.state {
            State::Loaded(page) => page.group.as_ref(),
            _ => None,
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
            market: Preferences::current(cx).marketplace,
            limit: PAGE_SIZE,
            offset: self.offset,
        };
        let user = self.user.clone();
        let friend = match &self.source {
            Source::Own => None,
            Source::Friend { id, .. } => Some(id.clone()),
        };
        let group = self.group.clone();
        self.load = Some(run(
            cx,
            move || {
                let group = group.as_deref();
                match friend {
                    None => user.collection(group, &opts),
                    Some(id) => user.friend_collection(&id, group, &opts),
                }
                .map(|(group, data, groups)| Page {
                    data,
                    query: opts.query,
                    group,
                    groups,
                })
            },
            |this, result, cx| {
                match result {
                    Ok(page) => {
                        this.filter_error = None;
                        // None if it was deleted, here or on another device.
                        this.group = page.group.as_ref().map(|g| g.id.clone());
                        let data = &page.data;
                        // The page may be past the end after removals.
                        if data.page.entries.is_empty() && this.offset > 0 && data.page.total > 0 {
                            this.offset = (data.page.total - 1) / PAGE_SIZE * PAGE_SIZE;
                            this.reload(cx);
                            return;
                        }
                        this.state = State::Loaded(Box::new(page));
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
        let slot = entry.slot();
        match self.shown().map(|g| g.id.clone()) {
            Some(group) => self.write(window, cx, move |user| {
                user.group_add(&group, &slot, delta).map(drop)
            }),
            None => self.write(window, cx, move |user| {
                user.collection_add(&slot, delta).map(drop)
            }),
        }
    }

    /// Run a write in the background, and say why if it failed.
    fn write(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&UserData) -> Result<(), String> + Send + 'static,
    ) {
        let user = self.user.clone();
        write_in(
            window,
            cx,
            Revision::collection_changed,
            move || work(&user),
            |_, result, window, cx| {
                if let Err(e) = result {
                    ui::notify_error(e, window, cx);
                }
            },
        );
    }

    /// Show a group, or the whole collection.
    fn show_group(&mut self, id: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if id == self.group {
            return;
        }
        self.group = id;
        self.offset = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        // A filter that can't be read would keep the page before shown.
        if self.filter_error.take().is_some() {
            self.filter.update(cx, |f, cx| f.set_value("", window, cx));
        }
        self.reload(cx);
        cx.notify();
    }

    /// Create a group with `cards`, or an empty one to show next.
    fn new_group(&mut self, cards: Cards, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        dialogs::open_new_group(window, cx, move |name, kind, window, cx| {
            let cards = cards.clone();
            let _ = this.update(cx, |this, cx| {
                let user = this.user.clone();
                let show = matches!(cards, Cards::None);
                write_in(
                    window,
                    cx,
                    Revision::collection_changed,
                    move || match cards {
                        Cards::None => user.create_group(&name, kind).map(|g| (g, None)),
                        Cards::Pile {
                            slot,
                            owned,
                            wanted,
                        } => {
                            let copies = match kind {
                                Kind::Owned => owned,
                                Kind::Wanted => wanted,
                            };
                            user.create_group_with(&name, kind, &slot, copies)
                                .map(|g| (g, None))
                        }
                        Cards::Matching { from, query } => user
                            .create_group_with_matching(&name, kind, from.as_deref(), &query)
                            .map(|(g, added)| (g, Some(added))),
                    },
                    move |this, result, window, cx| match result {
                        Ok((group, _)) if show => this.show_group(Some(group.id), window, cx),
                        Ok((group, Some(added))) => {
                            ui::notify_success(added_text(added, &group.name), window, cx)
                        }
                        Ok(_) => {}
                        Err(e) => ui::notify_error(e, window, cx),
                    },
                );
            });
        });
    }

    /// Put every card that matches the filter, on any page, in a group.
    fn add_all(
        &mut self,
        group: Group,
        from: Option<String>,
        query: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let user = self.user.clone();
        write_in(
            window,
            cx,
            Revision::collection_changed,
            move || {
                user.group_add_matching(&group.id, from.as_deref(), &query)
                    .map(|added| added_text(added, &group.name))
            },
            |_, result, window, cx| match result {
                Ok(text) => ui::notify_success(text, window, cx),
                Err(e) => ui::notify_error(e, window, cx),
            },
        );
    }

    fn rename_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(group) = self.shown().cloned() else {
            return;
        };
        let this = cx.entity().downgrade();
        dialogs::open_name_dialog(
            "Rename group",
            "Rename",
            &group.name.clone(),
            None,
            window,
            cx,
            move |name, _, window, cx| {
                // Writing the old name back could undo a rename that came in
                // from another device.
                if name == group.name {
                    return;
                }
                let id = group.id.clone();
                let _ = this.update(cx, |this, cx| {
                    this.write(window, cx, move |user| user.rename_group(&id, &name))
                });
            },
        );
    }

    fn delete_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(group) = self.shown().cloned() else {
            return;
        };
        let this = cx.entity().downgrade();
        dialogs::confirm(
            format!("Delete “{}”?", group.name),
            match group.kind {
                Kind::Owned => "Only the group is deleted. Its cards stay in your collection.",
                Kind::Wanted => "The group and its list of cards will be deleted.",
            },
            "Delete",
            window,
            cx,
            move |window, cx| {
                let id = group.id.clone();
                let _ = this.update(cx, |this, cx| {
                    this.write(window, cx, move |user| user.delete_group(&id))
                });
            },
        );
    }

    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = match self.shown() {
            Some(group) => ImportTarget::Group {
                id: group.id.clone(),
                name: group.name.clone(),
                kind: group.kind,
            },
            None => ImportTarget::Collection,
        };
        dialogs::open_import(self.user.clone(), target, window, cx, |_, _, _| {});
    }

    fn export(&mut self, style: Style, window: &mut Window, cx: &mut Context<Self>) {
        let user = self.user.clone();
        let group = self.shown().cloned();
        let what = match &group {
            Some(group) => format!("“{}”", group.name),
            None => "your collection".to_string(),
        };
        run_in(
            window,
            cx,
            move || match group {
                Some(group) => user.export_group(&group.id, style),
                None => user.export_collection(style),
            },
            move |_, result, window, cx| match result {
                Ok(exported) => {
                    let format = match style {
                        Style::Arena => "Arena",
                        Style::Mtgo => "MTGO",
                        Style::Csv => "CSV",
                    };
                    let what = format!("{what} ({format} format)");
                    ui::copy_to_clipboard(exported.text, &what, window, cx);
                    dialogs::notify_missing(&exported.missing, window, cx);
                }
                Err(e) => ui::notify_error(e, window, cx),
            },
        )
        .detach();
    }

    /// Save what's shown as a CSV file.
    fn save_csv(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let user = self.user.clone();
        let group = self.shown().cloned();
        let name = (group.as_ref()).map_or_else(|| "Collection".into(), |g| g.name.clone());
        dialogs::save_csv(
            &name,
            move || match &group {
                Some(group) => user.export_group(&group.id, Style::Csv),
                None => user.export_collection(Style::Csv),
            },
            window,
            cx,
        );
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let stats = match &self.state {
            State::Loaded(page) => {
                let s = &page.data.stats;
                format!(
                    "{} · {} · {}",
                    ui::plural(s.cards, "card", "cards"),
                    ui::plural(s.copies, "copy", "copies"),
                    ui::price(s.value(Preferences::current(cx).marketplace), cx)
                )
            }
            _ => String::new(),
        };
        let group = self.shown();
        let title: SharedString = match (&self.source, group) {
            (Source::Own, Some(group)) => group.name.clone().into(),
            (Source::Own, None) => "Collection".into(),
            (Source::Friend { username, .. }, Some(group)) => {
                format!("{username} · {}", group.name).into()
            }
            (Source::Friend { username, .. }, None) => format!("{username}'s collection").into(),
        };
        let in_group = group.is_some();
        let editable = self.editable();
        let this = cx.entity().downgrade();
        let export = ui::dropdown("collection-export")
            .outline()
            .icon(IconName::Copy)
            .label("Export")
            .dropdown_menu(move |menu, _, _| {
                let item = |label: &'static str, style: Style| {
                    let this = this.clone();
                    PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        let _ = this.update(cx, |this, cx| this.export(style, window, cx));
                    })
                };
                let csv = this.clone();
                menu.item(
                    PopupMenuItem::new("Save as CSV…").on_click(move |_, window, cx| {
                        let _ = csv.update(cx, |this, cx| this.save_csv(window, cx));
                    }),
                )
                .separator()
                .item(item("Copy as Arena list", Style::Arena))
                .item(item("Copy as MTGO list", Style::Mtgo))
            });
        let this = cx.entity().downgrade();
        let menu = Button::new("collection-group-menu")
            .icon(IconName::Ellipsis)
            .ghost()
            .small()
            .dropdown_menu(move |menu, _, _| {
                let item =
                    |label: &'static str,
                     action: fn(&mut Self, &mut Window, &mut Context<Self>)| {
                        let this = this.clone();
                        PopupMenuItem::new(label).on_click(move |_, window, cx| {
                            let _ = this.update(cx, |this, cx| action(this, window, cx));
                        })
                    };
                menu.item(item("Rename…", Self::rename_group))
                    .separator()
                    .item(item("Delete…", Self::delete_group))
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
                    .when(in_group, |header| header.child(menu))
            })
            .into_any_element()
    }

    /// The whole collection and each group, to pick what's shown.
    fn render_groups(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let State::Loaded(page) = &self.state else {
            return None;
        };
        let editable = self.editable();
        if !editable && page.groups.all.is_empty() {
            return None;
        }
        let chip =
            |id: Option<&str>, icon: Option<IconName>, name: SharedString, copies: Option<u32>| {
                let theme = cx.theme();
                let selected = self.group.as_deref() == id;
                let shows = id.map(str::to_string);
                h_flex()
                    .id(self.element_id(&format!("group-{}", id.unwrap_or("all"))))
                    .role(Role::Button)
                    .aria_label(name.clone())
                    .flex_none()
                    .max_w(px(240.))
                    .h(px(26.))
                    .px(px(10.))
                    .gap(px(6.))
                    .items_center()
                    .rounded_full()
                    .border_1()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .map(|s| {
                        if selected {
                            s.bg(theme.secondary_active)
                                .border_color(theme.muted_foreground)
                                .text_color(theme.foreground)
                        } else {
                            s.border_color(theme.border)
                                .text_color(theme.muted_foreground)
                                .hover(|s| s.bg(theme.secondary_hover))
                        }
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_group(shows.clone(), window, cx)
                    }))
                    .children(icon.map(|icon| Icon::new(icon).xsmall().flex_none()))
                    .child(div().min_w_0().truncate().child(name))
                    .children(copies.map(|n| div().flex_none().opacity(0.6).child(ui::count(n))))
                    .test_support()
            };
        Some(
            div()
                .id(self.element_id("groups"))
                .px_5()
                .pb_3()
                .max_h(px(GROUPS_HEIGHT))
                .overflow_y_scroll()
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap(px(6.))
                        .child(chip(None, None, "All cards".into(), None))
                        .children(page.groups.all.iter().map(|g| {
                            chip(
                                Some(&g.group.id),
                                Some(group_icon(g.group.kind)),
                                g.group.name.clone().into(),
                                Some(g.copies),
                            )
                        }))
                        .when(editable, |strip| {
                            strip.child(
                                Button::new("collection-new-group")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Plus)
                                    .label("New group")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.new_group(Cards::None, window, cx)
                                    })),
                            )
                        }),
                )
                .into_any_element(),
        )
    }

    /// The button on a row that puts its cards in groups.
    fn render_row_groups(
        &self,
        page: &Page,
        entry: &CollectionEntry,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pile = entry.slot();
        // Of each group, copies of the pile there, and copies to add to it.
        let shown = page.group.as_ref().map(|g| g.kind);
        let groups: Rc<[(GroupSummary, u32)]> = (page.groups.all.iter())
            .map(|g| (g.clone(), page.groups.copies(&g.group.id, &pile)))
            .collect();
        let copies = i32::try_from(entry.quantity).unwrap_or(i32::MAX);
        // Owning some doesn't mean wanting as many more.
        let wanted = match shown {
            Some(Kind::Wanted) => copies,
            _ => 1,
        };
        let owned = page.groups.owned(&pile) > 0;
        let names: Vec<&str> = (groups.iter().filter(|(_, n)| *n > 0))
            .map(|(g, _)| g.group.name.as_str())
            .collect();
        let tip = match names.as_slice() {
            [] => "Add to a group".to_string(),
            names => format!("In {}", names.join(", ")),
        };
        let this = cx.entity().downgrade();
        Button::new(ElementId::Name(format!("entry-groups-{}", entry.id).into()))
            .ghost()
            .xsmall()
            .icon(IconName::Folder)
            .map(|b| match names.len() {
                0 => b,
                n => b.label(n.to_string()),
            })
            .tooltip(tip)
            .dropdown_menu(move |menu, _, _| {
                let all: Vec<GroupSummary> = groups.iter().map(|(g, _)| g.clone()).collect();
                let new_group = {
                    let (this, pile) = (this.clone(), pile.clone());
                    move |window: &mut Window, cx: &mut App| {
                        let cards = Cards::Pile {
                            slot: pile.clone(),
                            owned: copies,
                            wanted,
                        };
                        let _ = this.update(cx, |this, cx| this.new_group(cards, window, cx));
                    }
                };
                ui::group_menu(
                    menu,
                    &all,
                    |g| {
                        let there = (groups.iter())
                            .find(|(o, _)| o.group.id == g.group.id)
                            .map_or(0, |(_, n)| *n);
                        let delta = match (there, g.group.kind) {
                            (0, Kind::Owned) => copies,
                            (0, Kind::Wanted) => wanted,
                            _ => i32::try_from(there).map_or(i32::MIN, |n| -n),
                        };
                        let label = match there {
                            0 => g.group.name.clone(),
                            n => format!("{}  ·  {}", g.group.name, ui::count(n)),
                        };
                        let (this, id, pile) = (this.clone(), g.group.id.clone(), pile.clone());
                        PopupMenuItem::new(label)
                            .checked(there > 0)
                            .disabled(there == 0 && g.group.kind == Kind::Owned && !owned)
                            .on_click(move |_, window, cx| {
                                let (id, pile) = (id.clone(), pile.clone());
                                let _ = this.update(cx, |this, cx| {
                                    this.write(window, cx, move |user| {
                                        user.group_add(&id, &pile, delta).map(drop)
                                    })
                                });
                            })
                    },
                    new_group,
                )
            })
            .into_any_element()
    }

    /// The button that puts all that's listed, on every page, in a group.
    fn render_add_all(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let State::Loaded(page) = &self.state else {
            return None;
        };
        let total = page.data.page.total;
        if !self.editable() || total == 0 {
            return None;
        }
        let from = page.group.as_ref().map(|g| g.id.clone());
        let query = page.query.clone();
        let groups: Rc<[GroupSummary]> = (page.groups.all.iter())
            .filter(|g| Some(&g.group.id) != from.as_ref())
            .cloned()
            .collect();
        let this = cx.entity().downgrade();
        Some(
            ui::dropdown("collection-add-all")
                .outline()
                .icon(IconName::Folder)
                .label(format!("Add all {}", ui::count(total as u64)))
                .tooltip("Add everything listed, on all pages, to a group")
                .dropdown_menu(move |menu, _, _| {
                    let new_group = {
                        let this = this.clone();
                        let cards = Cards::Matching {
                            from: from.clone(),
                            query: query.clone(),
                        };
                        move |window: &mut Window, cx: &mut App| {
                            let cards = cards.clone();
                            let _ = this.update(cx, |this, cx| this.new_group(cards, window, cx));
                        }
                    };
                    let item = |g: &GroupSummary| {
                        let (this, group) = (this.clone(), g.group.clone());
                        let (from, query) = (from.clone(), query.clone());
                        PopupMenuItem::new(group.name.clone()).on_click(move |_, window, cx| {
                            let (group, from, query) = (group.clone(), from.clone(), query.clone());
                            let _ = this.update(cx, |this, cx| {
                                this.add_all(group, from, query, window, cx)
                            });
                        })
                    };
                    ui::group_menu(menu, &groups, item, new_group)
                })
                .into_any_element(),
        )
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let add_all = self.render_add_all(cx);
        let theme = cx.theme();
        let sort = self.sort;
        let sort_label = SORTS
            .iter()
            .find(|(s, _)| *s == sort)
            .map_or("Name", |(_, l)| l);
        let this = cx.entity().downgrade();
        let sort_button = ui::dropdown(self.element_id("sort"))
            .outline()
            .label(format!("Sort: {sort_label}"))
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
            State::Loaded(page) => page.data.page.total,
            _ => 0,
        };
        let shown = match &self.state {
            State::Loaded(page) => page.data.page.entries.len(),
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
            .flex_wrap()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex_1()
                    .min_w(px(140.))
                    .max_w(px(520.))
                    .child(ui::text_box(&self.filter).cleanable(true)),
            )
            .child(sort_button)
            .children(add_all)
            .child(
                div()
                    .ml_auto()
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
        let State::Loaded(page) = &self.state else {
            return Vec::new();
        };
        let entries = &page.data.page.entries;
        let entries: Vec<CollectionEntry> =
            entries[range.start.min(entries.len())..range.end.min(entries.len())].to_vec();
        entries.iter().map(|e| self.render_row(e, cx)).collect()
    }

    fn render_row(&mut self, entry: &CollectionEntry, cx: &mut Context<Self>) -> AnyElement {
        let thumb_h = px(THUMB_WIDTH) * CARD_ASPECT;
        let image = entry.card.as_ref().and_then(|c| {
            let url = c.image_normal.as_deref()?;
            let key = ImageKey::new(&c.id, 0, ImageSize::Normal);
            Some(self.images.update(cx, |store, _| store.request(&key, url)))
        });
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
        let unit = entry.unit_price(Preferences::current(cx).marketplace);
        let selected = self.selected.as_deref() == Some(entry.card_id.as_str());
        let open_id = entry.card_id.clone();
        let (dec, inc) = (entry.clone(), entry.clone());
        let row_id = entry.id.clone();
        let editable = self.editable();
        // Copies there are to put in the group shown, if that's limited.
        let (groups, limit) = match &self.state {
            State::Loaded(page) if editable => (
                Some(self.render_row_groups(page, entry, cx)),
                (page.group.as_ref())
                    .filter(|g| g.kind == Kind::Owned)
                    .map(|_| page.groups.owned(&entry.slot())),
            ),
            _ => (None, None),
        };
        let theme = cx.theme();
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
            .children(groups.map(|g| h_flex().w(px(44.)).flex_none().justify_end().child(g)))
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
                        v_flex()
                            .w(px(32.))
                            .items_center()
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(
                                if editable {
                                    entry.quantity.to_string()
                                } else {
                                    format!("×{}", entry.quantity)
                                },
                            ))
                            .children(limit.map(|owned| {
                                Label::new(format!("of {}", ui::count(owned)))
                                    .id(ElementId::Name(format!("entry-owned-{row_id}").into()))
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                            })),
                    )
                    .when(editable, |s| {
                        s.child(
                            ui::icon_button(
                                ElementId::Name(format!("entry-inc-{row_id}").into()),
                                IconName::Plus,
                            )
                            .disabled(limit.is_some_and(|owned| entry.quantity >= owned))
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
                        ui::price(u * f64::from(entry.quantity), cx)
                    })))
                    .when(entry.quantity > 1, |s| {
                        s.child(div().text_xs().text_color(theme.muted_foreground).child(
                            unit.map_or(String::new(), |u| format!("{} each", ui::price(u, cx))),
                        ))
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
        let group = self.shown();
        let (empty_title, empty_text): (SharedString, &str) = match (&self.source, group) {
            (Source::Own, None) => (
                "Your collection is empty".into(),
                "Import a card list, or add cards from any card's detail panel.",
            ),
            (Source::Own, Some(group)) => (
                format!("“{}” is empty", group.name).into(),
                match group.kind {
                    Kind::Owned => {
                        "Import a list, or add cards with the folder buttons in All cards or from any card's detail panel."
                    }
                    Kind::Wanted => {
                        "Import a list, or add the cards you're after from any card's detail panel."
                    }
                },
            ),
            (Source::Friend { .. }, Some(group)) => (
                format!("“{}” is empty", group.name).into(),
                "Cards they add show up here.",
            ),
            (Source::Friend { username, .. }, None) => (
                format!("{username}'s collection is empty").into(),
                "Cards they add show up here.",
            ),
        };
        let body: AnyElement = match &self.state {
            State::Loading if own => message("Loading your collection…", cx),
            State::Loading => message("Loading…", cx),
            State::Failed(e) => message(format!("Couldn't load the collection: {e}"), cx),
            State::Loaded(page) if page.data.page.total == 0 && page.data.stats.copies == 0 => {
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(
                        Label::new(empty_title)
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        Label::new(empty_text)
                            .text_sm()
                            .text_color(theme.muted_foreground),
                    )
                    .into_any_element()
            }
            State::Loaded(page) if page.data.page.entries.is_empty() && group.is_some() => {
                message("No cards in this group match this filter.", cx)
            }
            State::Loaded(page) if page.data.page.entries.is_empty() && own => {
                message("No cards in your collection match this filter.", cx)
            }
            State::Loaded(page) if page.data.page.entries.is_empty() => {
                message("No cards in this collection match this filter.", cx)
            }
            State::Loaded(page) => {
                let count = page.data.page.entries.len();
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
            .children(self.render_groups(cx))
            .child(self.render_toolbar(cx))
            .children(problem)
            .child(body)
    }
}

/// What putting everything listed in `group` did.
fn added_text(added: Added, group: &str) -> String {
    if added.not_owned == added.matching {
        return "None of these cards are in your collection.".into();
    }
    let mut text = match added.copies {
        0 => format!("Those are all in “{group}” already."),
        n => format!("Added {} to “{group}”.", ui::plural(n, "copy", "copies")),
    };
    if added.not_owned > 0 {
        let left_out = ui::plural(added.not_owned, "entry isn't", "entries aren't");
        text.push_str(&format!(" {left_out} in your collection."));
    }
    text
}

fn group_icon(kind: Kind) -> IconName {
    match kind {
        Kind::Owned => IconName::Folder,
        Kind::Wanted => IconName::Heart,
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

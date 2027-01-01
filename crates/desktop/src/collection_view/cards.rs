//! A page of the collection's piles, in one of the [`Layout`]s.

use std::ops::Range;

use gpui_kit::component::button::Button;
use gpui_kit::component::label::Label;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, Div, ElementId, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Stateful, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window, div, px, uniform_list,
};
use scrollrack_core::collection::{CollectionEntry, Sort};
use scrollrack_core::groups::Kind;
use scrollrack_core::model::{Condition, Finish, text};

use super::{CollectionEvent, CollectionView, Page, Source, State};
use crate::card_grid::{self, CARD_ASPECT, PREVIEW_ROOM, TILE_FOOTER, TILE_GAP};
use crate::image_cache::{ImageKey, ImageSize, ImageState, card_image};
use crate::mana;
use crate::preferences::Preferences;
use crate::ui;
use crate::user_data::UserData;

/// Around what's shown, in line with the header.
const PADDING: f32 = 20.;

/// Of the list.
const ROW_HEIGHT: f32 = 60.;
const THUMB_WIDTH: f32 = 38.;
/// Of the list's condition and language.
const TAGS_WIDTH: f32 = 150.;
/// From this width on, the image of a row's card fits between the name and the
/// tags.
const LIST_PREVIEW_ROOMY: f32 = 1000.;
/// Narrower than this, the image of a row's card would cover its name, and
/// goes beside the list.
const LIST_PREVIEW_MIN: f32 = 770.;

const TABLE_ROW_HEIGHT: f32 = 30.;
/// Between what's in a row, of the list too.
const COLUMN_GAP: f32 = 12.;
/// The narrowest the table's names get.
const NAME_MIN_WIDTH: f32 = 110.;

/// How a collection shows its cards.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Layout {
    #[default]
    List,
    Table,
    Grid,
}

impl Layout {
    pub const ALL: [Layout; 3] = [Layout::List, Layout::Table, Layout::Grid];

    pub fn label(self) -> &'static str {
        match self {
            Layout::List => "List",
            Layout::Table => "Table",
            Layout::Grid => "Grid",
        }
    }

    /// What the setting says.
    fn key(self) -> &'static str {
        match self {
            Layout::List => "list",
            Layout::Table => "table",
            Layout::Grid => "grid",
        }
    }

    /// The one picked last, from the setting `name`.
    pub fn load(user: &UserData, name: &'static str) -> Layout {
        let [key] = user.settings([name]).unwrap_or_else(|e| {
            eprintln!("can't read how the collection is shown: {e}");
            Default::default()
        });
        key.and_then(|key| Layout::ALL.into_iter().find(|l| l.key() == key))
            .unwrap_or_default()
    }

    /// To be written by [`UserData::save_settings`].
    pub fn queue(self, user: &UserData, name: &'static str) {
        user.queue_settings([(name, self.key().to_string())]);
    }
}

/// A column of the table.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Column {
    /// Between the buttons that change it.
    Quantity,
    Name,
    Cost,
    Type,
    /// And the number in it.
    Set,
    Rarity,
    Condition,
    /// Of one copy.
    Price,
    /// Of all of them.
    Value,
    /// The button that puts the pile in groups.
    Groups,
}

impl Column {
    const ALL: [Column; 10] = [
        Column::Quantity,
        Column::Name,
        Column::Cost,
        Column::Type,
        Column::Set,
        Column::Rarity,
        Column::Condition,
        Column::Price,
        Column::Value,
        Column::Groups,
    ];

    /// Those that fit in `width`. Without `editable` there are no groups to
    /// put cards in.
    fn fitting(width: f32, editable: bool) -> Vec<Column> {
        let mut shown = vec![Column::Quantity, Column::Name];
        if editable {
            shown.push(Column::Groups);
        }
        let taken = |c: Column| c.width().unwrap_or(NAME_MIN_WIDTH) + COLUMN_GAP;
        let mut left = width + COLUMN_GAP - shown.iter().map(|c| taken(*c)).sum::<f32>();
        for column in [
            Column::Value,
            Column::Set,
            Column::Condition,
            Column::Cost,
            Column::Type,
            Column::Price,
            Column::Rarity,
        ] {
            left -= taken(column);
            if left < 0. {
                break;
            }
            shown.push(column);
        }
        let mut columns = Column::ALL.to_vec();
        columns.retain(|c| shown.contains(c));
        columns
    }

    /// Whether a card's image can be over the columns after the name without
    /// covering the groups button.
    fn fit_preview(shown: &[Column]) -> bool {
        let room: f32 = (shown.iter())
            .filter(|c| !matches!(c, Column::Quantity | Column::Groups))
            .filter_map(|c| c.width())
            .map(|width| width + COLUMN_GAP)
            .sum();
        room >= PREVIEW_ROOM
    }

    /// The name takes what's left.
    fn width(self) -> Option<f32> {
        Some(match self {
            Column::Quantity => 84.,
            Column::Name => return None,
            Column::Cost => 104.,
            Column::Type => 180.,
            Column::Set => 84.,
            Column::Rarity => 76.,
            Column::Condition => 40.,
            Column::Price | Column::Value => 68.,
            Column::Groups => 44.,
        })
    }

    fn label(self) -> &'static str {
        match self {
            Column::Quantity => "Qty",
            Column::Name => "Name",
            Column::Cost => "Cost",
            Column::Type => "Type",
            Column::Set => "Set",
            Column::Rarity => "Rarity",
            Column::Condition => "Cond.",
            Column::Price => "Price",
            Column::Value => "Value",
            Column::Groups => "",
        }
    }

    /// What clicking the header sorts by, and whether that's from high to low.
    fn sort(self) -> Option<(Sort, bool)> {
        match self {
            Column::Name => Some((Sort::Name, false)),
            Column::Set => Some((Sort::Set, true)),
            Column::Value => Some((Sort::Value, true)),
            _ => None,
        }
    }

    /// An empty cell.
    fn cell(self) -> Div {
        let cell = div().min_w_0();
        let cell = match self.width() {
            Some(width) => cell.w(px(width)).flex_none(),
            None => cell.flex_1(),
        };
        match self {
            Column::Price | Column::Value | Column::Groups => cell.flex().justify_end(),
            Column::Quantity => cell.flex().justify_center(),
            _ => cell,
        }
    }
}

impl CollectionView {
    /// The setting for how this collection is shown. Apart from each other:
    /// they're looked at for different reasons.
    pub(super) fn layout_setting(&self) -> &'static str {
        match self.source {
            Source::Own => "collection_layout",
            Source::Friend { .. } => "friend_collection_layout",
        }
    }

    pub(super) fn render_cards(
        &self,
        page: &Page,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let layout = self.layout.unwrap_or_default();
        let count = page.data.page.entries.len();
        let (columns, tile) = card_grid::tiles(f32::from(self.width) - 2. * PADDING);
        let (rows, header) = match layout {
            Layout::List => (count, None),
            Layout::Table => (count, Some(self.render_table_header(cx))),
            Layout::Grid => {
                // Twice what fits, for those just out of view.
                let line = f32::from(tile * CARD_ASPECT) + TILE_FOOTER + TILE_GAP;
                let lines = f32::from(window.viewport_size().height) / line;
                let images = 2 * columns * lines.ceil() as usize;
                (self.decoded).update(cx, |decoded, _| decoded.reserve(images));
                (count.div_ceil(columns), None)
            }
        };
        let list = uniform_list(
            self.element_id("rows"),
            rows,
            cx.processor(move |this, range: Range<usize>, _, cx| match layout {
                Layout::Grid => this.render_tiles(range, columns, tile, cx),
                _ => this.render_rows(range, layout, cx),
            }),
        )
        .track_scroll(&self.scroll)
        .when(layout == Layout::Grid, |s| s.pt(px(TILE_GAP)))
        .size_full();
        v_flex()
            .flex_1()
            .min_h_0()
            .children(header)
            .child(
                div()
                    .id(self.element_id("cards"))
                    .flex_1()
                    .min_h_0()
                    .relative()
                    // The rows move from under the pointer.
                    .on_scroll(cx.listener(|this, _, _, cx| this.set_hovered(None, cx)))
                    .child(list)
                    .vertical_scrollbar(&self.scroll)
                    .test_support(),
            )
            .into_any_element()
    }

    fn render_rows(
        &self,
        range: Range<usize>,
        layout: Layout,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let State::Loaded(page) = &self.state else {
            return Vec::new();
        };
        let entries = &page.data.page.entries;
        (range.filter_map(|ix| entries.get(ix)))
            .map(|entry| match layout {
                Layout::Table => self.render_table_row(page, entry, cx),
                _ => self.render_row(page, entry, cx),
            })
            .collect()
    }

    /// Lines of tiles side by side.
    fn render_tiles(
        &self,
        range: Range<usize>,
        columns: usize,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let State::Loaded(page) = &self.state else {
            return Vec::new();
        };
        let lines = page.data.page.entries.chunks(columns);
        lines
            .skip(range.start)
            .take(range.len())
            .map(|line| {
                let tiles: Vec<AnyElement> = (line.iter())
                    .map(|entry| self.render_tile(page, entry, width, cx))
                    .collect();
                h_flex()
                    .items_start()
                    .px(px(PADDING))
                    .pb(px(TILE_GAP))
                    .gap(px(TILE_GAP))
                    .children(tiles)
                    .into_any_element()
            })
            .collect()
    }

    /// What a pile is drawn in: clicking it opens the card.
    fn entry_element(
        &self,
        name: &str,
        entry: &CollectionEntry,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (card_id, finish) = (entry.card_id.clone(), entry.finish);
        div()
            .id(self.element_id(&format!("{name}-{}", entry.id)))
            .cursor_pointer()
            .on_click(cx.listener(move |_, _, _, cx| {
                let card_id = card_id.clone();
                cx.emit(CollectionEvent::OpenCard { card_id, finish })
            }))
    }

    /// An [`entry_element`](Self::entry_element) as wide as the page, which is
    /// the hovered one while the pointer is on it.
    fn row_element(
        &self,
        name: &str,
        entry: &CollectionEntry,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (moved, left) = (entry.id.clone(), entry.id.clone());
        let selected = self.is_selected(entry);
        let row = self
            .entry_element(name, entry, cx)
            .on_mouse_move(
                cx.listener(move |this, _, _, cx| this.set_hovered(Some(moved.clone()), cx)),
            )
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                // The pointer may be on another one already.
                if !hovered && this.hovered.as_ref() == Some(&left) {
                    this.set_hovered(None, cx);
                }
            }));
        let theme = cx.theme();
        row.relative()
            .flex()
            .items_center()
            .when(selected, |s| s.bg(theme.secondary))
            .hover(|s| s.bg(theme.secondary_hover))
    }

    fn is_selected(&self, entry: &CollectionEntry) -> bool {
        self.selected.as_deref() == Some(entry.card_id.as_str())
    }

    /// The image of a row's card while it's hovered. Its left edge is still to
    /// be placed.
    fn row_preview(&self, entry: &CollectionEntry, cx: &mut App) -> Option<Div> {
        (entry.card.as_ref())
            .filter(|_| self.hovered.as_ref() == Some(&entry.id))
            .map(|card| card_grid::preview(card, entry.finish, &self.images, &self.decoded, cx))
    }

    /// Copies there are to put in the group shown, if that's limited.
    fn limit(&self, page: &Page, entry: &CollectionEntry) -> Option<u32> {
        (page.group.as_ref())
            .filter(|g| self.editable() && g.kind == Kind::Owned)
            .map(|_| page.groups.owned(&entry.slot()))
    }

    /// The buttons that remove and add a copy, if they can be.
    fn render_steps(
        &self,
        entry: &CollectionEntry,
        limit: Option<u32>,
        cx: &mut Context<Self>,
    ) -> [Option<Button>; 2] {
        let full = limit.is_some_and(|owned| entry.quantity >= owned);
        [
            ("dec", IconName::Minus, -1, false),
            ("inc", IconName::Plus, 1, full),
        ]
        .map(|(name, icon, delta, disabled)| {
            let changed = entry.clone();
            self.editable().then(|| {
                ui::icon_button(
                    ElementId::Name(format!("entry-{name}-{}", entry.id).into()),
                    icon,
                )
                .disabled(disabled)
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.change(&changed, delta, window, cx)
                }))
            })
        })
    }

    /// How many copies there are, in one line with the buttons that change it.
    fn render_quantity(&self, page: &Page, entry: &CollectionEntry, cx: &mut Context<Self>) -> Div {
        let limit = self.limit(page, entry);
        let [remove, add] = self.render_steps(entry, limit, cx);
        h_flex()
            .flex_none()
            .gap(px(2.))
            .children(remove)
            .child(
                h_flex()
                    .min_w(px(18.))
                    .flex_none()
                    .justify_center()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.quantity(entry))
                    .children(limit.map(|owned| {
                        Label::new(format!("/{}", ui::count(owned)))
                            .id(ElementId::Name(format!("entry-owned-{}", entry.id).into()))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(cx.theme().muted_foreground)
                    })),
            )
            .children(add)
    }

    fn quantity(&self, entry: &CollectionEntry) -> String {
        match self.editable() {
            true => entry.quantity.to_string(),
            false => format!("×{}", entry.quantity),
        }
    }

    fn render_row(
        &self,
        page: &Page,
        entry: &CollectionEntry,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let image = entry.card.as_ref().and_then(|c| {
            let url = c.image_normal.as_deref()?;
            let key = ImageKey::new(&c.id, 0, ImageSize::Normal);
            Some(self.images.update(cx, |store, _| store.request(&key, url)))
        });
        let foiling = (entry.card.as_ref()).and_then(|c| c.foiling.on(entry.finish));
        let picture = match image {
            Some(ImageState::Ready(path)) => Some(
                card_image(path, foiling, &self.decoded)
                    .absolute()
                    .inset_0()
                    .size_full()
                    .rounded(px(3.)),
            ),
            _ => None,
        };
        let mut set_line = match &entry.card {
            Some(c) => format!(
                "{} · {} #{}",
                c.set_name,
                c.set_code.to_uppercase(),
                c.collector_number
            ),
            None => entry.card_id.clone(),
        };
        // The picture is too small to tell every foil by.
        if entry.finish != Finish::Nonfoil {
            set_line = format!("{set_line} · {}", entry.finish.display_name());
        }
        let unit = entry.unit_price(Preferences::current(cx).marketplace);
        let groups = (self.editable()).then(|| self.render_row_groups(page, entry, cx));
        let limit = self.limit(page, entry);
        let [remove, add] = self.render_steps(entry, limit, cx);
        let row = self.row_element("entry", entry, cx);
        // Up to the tags, or over them and up to the buttons.
        let preview_edge = match f32::from(self.width) >= LIST_PREVIEW_ROOMY {
            true => PREVIEW_ROOM + TAGS_WIDTH + COLUMN_GAP,
            false => PREVIEW_ROOM,
        };
        let mut preview = self.row_preview(entry, cx);
        let in_row = preview.take_if(|_| f32::from(self.width) >= LIST_PREVIEW_MIN);
        let theme = cx.theme();
        let tag = |text: String| {
            div()
                .px(px(6.))
                .rounded(px(4.))
                .text_xs()
                .bg(theme.muted)
                .text_color(theme.muted_foreground)
                .child(text)
        };
        row.w_full()
            .h(px(ROW_HEIGHT))
            .px(px(PADDING))
            .gap(px(COLUMN_GAP))
            .border_b_1()
            .border_color(theme.border.opacity(0.6))
            .children(preview.map(|p| p.left_full()))
            .child(
                div()
                    .relative()
                    .w(px(THUMB_WIDTH))
                    .h(px(THUMB_WIDTH) * CARD_ASPECT)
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
                                    .child(entry_name(entry)),
                            )
                            .children(game_changer(entry))
                            .children(render_cost(entry, cx)),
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
                    .relative()
                    .w(px(TAGS_WIDTH))
                    .flex_none()
                    .gap_1()
                    .child(tag(entry.condition.label().into()))
                    .children(foreign(entry).map(tag))
                    .children(in_row.map(|p| p.right(px(preview_edge)))),
            )
            .children(groups.map(|g| h_flex().w(px(44.)).flex_none().justify_end().child(g)))
            .child(
                h_flex()
                    .flex_none()
                    .gap_1()
                    .items_center()
                    .children(remove)
                    .child(
                        v_flex()
                            .w(px(32.))
                            .items_center()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(self.quantity(entry)),
                            )
                            .children(limit.map(|owned| {
                                Label::new(format!("of {}", ui::count(owned)))
                                    .id(ElementId::Name(format!("entry-owned-{}", entry.id).into()))
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                            })),
                    )
                    .children(add),
            )
            .child(
                v_flex()
                    .w(px(84.))
                    .flex_none()
                    .items_end()
                    .child(div().text_sm().child(value(entry, cx)))
                    .when(entry.quantity > 1, |s| {
                        s.child(div().text_xs().text_color(theme.muted_foreground).child(
                            unit.map_or(String::new(), |u| format!("{} each", ui::price(u, cx))),
                        ))
                    }),
            )
            .test_support()
            .into_any_element()
    }

    /// The table's columns, as wide as it is now.
    fn columns(&self) -> Vec<Column> {
        Column::fitting(f32::from(self.width) - 2. * PADDING, self.editable())
    }

    fn render_table_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let foreground = cx.theme().foreground;
        let cells = (self.columns().into_iter())
            .map(|column| {
                let Some((sort, descending)) = column.sort() else {
                    return column.cell().child(column.label()).into_any_element();
                };
                let sorted = self.sort == sort;
                let arrow = match descending {
                    true => IconName::ArrowDown,
                    false => IconName::ArrowUp,
                };
                let label = h_flex()
                    .id(self.element_id(&format!("sort-{}", column.label())))
                    .gap(px(2.))
                    .cursor_pointer()
                    .hover(|s| s.text_color(foreground))
                    .when(sorted, |s| s.text_color(foreground))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_sort(sort, cx)))
                    .child(column.label())
                    .children(sorted.then(|| Icon::new(arrow).size(px(12.))))
                    .test_support();
                column.cell().child(label).into_any_element()
            })
            .collect::<Vec<_>>();
        let theme = cx.theme();
        h_flex()
            .flex_none()
            .h(px(TABLE_ROW_HEIGHT))
            .px(px(PADDING))
            .gap(px(COLUMN_GAP))
            .border_b_1()
            .border_color(theme.border.opacity(0.6))
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.muted_foreground)
            .children(cells)
            .into_any_element()
    }

    fn render_table_row(
        &self,
        page: &Page,
        entry: &CollectionEntry,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let card = entry.card.as_ref();
        let columns = self.columns();
        let mut preview = self.row_preview(entry, cx);
        // Without room for it there, it's beside the row.
        let mut beside_name = preview.take_if(|_| Column::fit_preview(&columns));
        let (muted, chip) = (cx.theme().muted_foreground, cx.theme().muted);
        let cells = (columns.into_iter())
            .map(|column| {
                let cell = column.cell();
                let muted_text = |text: String| div().truncate().text_color(muted).child(text);
                match column {
                    Column::Quantity => cell.child(self.render_quantity(page, entry, cx)),
                    Column::Name => {
                        cell.relative()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().min_w_0().truncate().child(entry_name(entry)))
                            .children(card_grid::finish_chip(entry.finish))
                            .children(game_changer(entry))
                            .children(foreign(entry).map(|lang| {
                                (card_grid::chip().bg(chip).text_color(muted)).child(lang)
                            }))
                            .children(beside_name.take().map(|p| p.left_full()))
                    }
                    Column::Cost => cell.overflow_hidden().children(render_cost(entry, cx)),
                    Column::Type => {
                        cell.children(card.and_then(|c| c.type_line.clone()).map(muted_text))
                    }
                    Column::Set => cell.children(card.map(|c| {
                        let set = c.set_code.to_uppercase();
                        muted_text(format!("{set} #{}", c.collector_number))
                    })),
                    Column::Rarity => {
                        cell.children(card.map(|c| muted_text(text::capitalized(&c.rarity))))
                    }
                    Column::Condition => cell.child(muted_text(entry.condition.label().into())),
                    Column::Price => cell.child(muted_text(
                        (entry.unit_price(Preferences::current(cx).marketplace))
                            .map_or("—".into(), |unit| ui::price(unit, cx)),
                    )),
                    Column::Value => cell.child(value(entry, cx)),
                    Column::Groups => cell.child(self.render_row_groups(page, entry, cx)),
                }
            })
            .collect::<Vec<_>>();
        self.row_element("row", entry, cx)
            .w_full()
            .h(px(TABLE_ROW_HEIGHT))
            .px(px(PADDING))
            .gap(px(COLUMN_GAP))
            .text_sm()
            .children(preview.map(|p| p.left_full()))
            .children(cells)
            .test_support()
            .into_any_element()
    }

    /// A card's image, with what its pile has that others of it may not, over
    /// the same controls as in a row.
    fn render_tile(
        &self,
        page: &Page,
        entry: &CollectionEntry,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let face = match &entry.card {
            Some(card) => {
                let (images, decoded) = (&self.images, &self.decoded);
                card_grid::picture(card, entry.finish, width, images, decoded, cx)
            }
            None => card_grid::unknown(entry_name(entry), entry.finish, width, cx),
        };
        let groups = (self.editable()).then(|| self.render_row_groups(page, entry, cx));
        let quantity = self.render_quantity(page, entry, cx);
        let tile = self.entry_element("tile", entry, cx);
        let theme = cx.theme();
        let worn = (entry.condition != Condition::NearMint).then(|| entry.condition.label());
        let chips = (worn.map(str::to_string).into_iter())
            .chain(foreign(entry))
            .map(|text| {
                (card_grid::chip().shadow_sm())
                    .bg(theme.background)
                    .text_color(theme.foreground)
                    .child(text)
            });
        v_flex()
            .w(width)
            .flex_none()
            .child(
                tile.relative()
                    .child(face.when(self.is_selected(entry), |s| s.border_color(theme.ring)))
                    .child(
                        h_flex()
                            .absolute()
                            .bottom(px(8.))
                            .left(px(8.))
                            .gap_1()
                            .children(chips),
                    )
                    .test_support(),
            )
            .child(
                h_flex()
                    .h(px(TILE_FOOTER))
                    .gap(px(2.))
                    .text_sm()
                    .child(quantity)
                    .child(div().flex_1())
                    .children(groups)
                    .child(value(entry, cx)),
            )
            .into_any_element()
    }
}

fn entry_name(entry: &CollectionEntry) -> String {
    (entry.card.as_ref()).map_or_else(|| "Unknown printing".into(), |c| c.name.clone())
}

fn render_cost(entry: &CollectionEntry, cx: &App) -> Option<impl IntoElement + use<>> {
    let cost = entry.card.as_ref()?.mana_cost.as_deref()?;
    (!cost.is_empty()).then(|| mana::mana_cost(cost, cx))
}

fn game_changer(entry: &CollectionEntry) -> Option<impl IntoElement + use<>> {
    let card = entry.card.as_ref()?;
    (card.game_changer).then(|| card_grid::game_changer_chip(&entry.id.to_string()))
}

/// A pile's language, unless it's English.
fn foreign(entry: &CollectionEntry) -> Option<String> {
    (entry.lang != "en").then(|| entry.lang.to_uppercase())
}

/// What a pile's copies are worth together.
fn value(entry: &CollectionEntry, cx: &App) -> String {
    let unit = entry.unit_price(Preferences::current(cx).marketplace);
    unit.map_or("—".into(), |u| {
        ui::price(u * f64::from(entry.quantity), cx)
    })
}

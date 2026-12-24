//! The deck's cards, grouped and sorted, in one of the [`Layout`]s.

use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::component::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex, v_virtual_list};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, App, Context, Div, Edges, ElementId, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, WeakEntity, anchored, deferred, div, linear_color_stop,
    linear_gradient, px, rgb, size,
};
use mooligan_core::decks::DeckCard;
use mooligan_core::decks::arrange::{Group, GroupBy, Section, Sort, SortBy, TypeGroup, arrange};
use mooligan_core::model::{Board, CardSummary, Finish, text};

use super::{DeckEditor, SIDEBAR_WIDTH, fading, type_symbol};
use crate::card_grid::{self, CARD_ASPECT};
use crate::mana;
use crate::preferences::Preferences;
use crate::ui;
use crate::user_data::{DeckPage, UserData};

/// Width of the image shown next to a hovered card.
const PREVIEW_WIDTH: f32 = 260.;
/// Around the preview: to what it's beside, and to the window's edges.
const PREVIEW_GAP: f32 = 12.;
/// Around the cards.
pub(super) const PADDING: f32 = 16.;
const BOARD_TITLE_HEIGHT: f32 = 44.;
const GROUP_TITLE_HEIGHT: f32 = 28.;
/// Of the table.
const ROW_HEIGHT: f32 = 30.;

/// The grid's tiles are at least this wide, which fits their controls.
pub(super) const TILE_MIN_WIDTH: f32 = 164.;
pub(super) const TILE_GAP: f32 = 12.;
const TILE_FOOTER: f32 = 28.;

/// Left of a pile's cards, for how many copies there are.
const GUTTER: f32 = 26.;
const PILE_MIN_WIDTH: f32 = 200.;
const PILE_MAX_WIDTH: f32 = 270.;
const PILE_GAP: f32 = 14.;
/// What shows of a card under the next one: its name and mana cost.
const STRIP: f32 = 30.;
/// Groups with more cards than this are split into several piles.
const MAX_PILE: usize = 15;

const COLUMN_GAP: f32 = 12.;
/// The narrowest the table's names get.
const NAME_MIN_WIDTH: f32 = 110.;

/// How decks show their cards.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Layout {
    #[default]
    Table,
    /// Piles of overlapping images.
    Stacks,
    Grid,
}

impl Layout {
    pub const ALL: [Layout; 3] = [Layout::Table, Layout::Stacks, Layout::Grid];

    pub fn label(self) -> &'static str {
        match self {
            Layout::Table => "Table",
            Layout::Stacks => "Stacks",
            Layout::Grid => "Grid",
        }
    }

    /// What the setting says.
    fn key(self) -> &'static str {
        match self {
            Layout::Table => "table",
            Layout::Stacks => "stacks",
            Layout::Grid => "grid",
        }
    }
}

/// How decks are shown. One choice for all decks, kept as settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct View {
    pub layout: Layout,
    pub group: GroupBy,
    pub sort: Sort,
}

impl View {
    const LAYOUT: &str = "deck_layout";
    const GROUP: &str = "deck_group";
    const SORT: &str = "deck_sort";

    /// The usual, but for what was picked.
    pub fn load(user: &UserData) -> View {
        let names = [Self::LAYOUT, Self::GROUP, Self::SORT];
        let [layout, group, sort] = user.settings(names).unwrap_or_else(|e| {
            eprintln!("can't read how decks are shown: {e}");
            Default::default()
        });
        let layout = layout.and_then(|key| Layout::ALL.into_iter().find(|l| l.key() == key));
        View {
            layout: layout.unwrap_or_default(),
            group: (group.and_then(|key| GroupBy::from_key(&key))).unwrap_or_default(),
            sort: (sort.and_then(|key| Sort::from_key(&key))).unwrap_or_default(),
        }
    }

    /// To be written by [`UserData::save_settings`].
    pub fn queue(self, user: &UserData) {
        user.queue_settings([
            (Self::LAYOUT, self.layout.key().to_string()),
            (Self::GROUP, self.group.as_str().to_string()),
            (Self::SORT, self.sort.to_key()),
        ]);
    }
}

/// What the layouts scroll by.
enum Line {
    Board(Board, u32),
    Group(GroupTitle),
    /// Tiles side by side.
    Tiles(Vec<usize>),
    /// Columns of piles.
    Piles(Vec<Vec<Pile>>),
    Row(usize),
}

/// What a group's cards share, and how many copies.
struct GroupTitle {
    label: String,
    kind: Option<TypeGroup>,
    copies: u32,
}

impl GroupTitle {
    fn of(group: &Group) -> Option<GroupTitle> {
        let key = group.key.as_ref()?;
        Some(GroupTitle {
            label: key.label(),
            kind: key.kind(),
            copies: group.copies,
        })
    }
}

/// Cards on top of each other: a group, or a part of one.
struct Pile {
    /// Of the group's first pile.
    title: Option<GroupTitle>,
    /// The height kept for the title, so that the group's piles line up.
    head: f32,
    cards: Vec<usize>,
}

impl Pile {
    fn height(&self, card: f32) -> f32 {
        self.head + STRIP * (self.cards.len() - 1) as f32 + card
    }
}

/// Split groups into piles, and those into columns no taller than the tallest
/// pile there can be. `card` is how tall a card is.
fn piles(groups: Vec<(Option<GroupTitle>, Vec<usize>)>, card: f32) -> Vec<Vec<Pile>> {
    let tallest = GROUP_TITLE_HEIGHT + STRIP * (MAX_PILE - 1) as f32 + card;
    let mut columns: Vec<Vec<Pile>> = Vec::new();
    let mut height = 0.;
    for (mut title, group) in groups {
        let head = title.as_ref().map_or(0., |_| GROUP_TITLE_HEIGHT);
        // Evenly: no pile of one card after a full one.
        let parts = group.len().div_ceil(MAX_PILE);
        for cards in group.chunks(group.len().div_ceil(parts)) {
            let pile = Pile {
                title: title.take(),
                head,
                cards: cards.to_vec(),
            };
            let taller = height + PILE_GAP + pile.height(card);
            match columns.last_mut() {
                Some(column) if taller <= tallest => {
                    height = taller;
                    column.push(pile);
                }
                _ => {
                    height = pile.height(card);
                    columns.push(vec![pile]);
                }
            }
        }
    }
    columns
}

fn column_height(piles: &[Pile], card: f32) -> f32 {
    let gaps = PILE_GAP * (piles.len() - 1) as f32;
    piles.iter().map(|p| p.height(card)).sum::<f32>() + gaps
}

/// A column of the table, besides the menu at the end of a row.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Column {
    /// Between the buttons that change it.
    Quantity,
    Name,
    Cost,
    Type,
    Set,
    Rarity,
    Price,
    Owned,
}

impl Column {
    const ALL: [Column; 8] = [
        Column::Quantity,
        Column::Name,
        Column::Cost,
        Column::Type,
        Column::Set,
        Column::Rarity,
        Column::Price,
        Column::Owned,
    ];

    /// Those that fit in `width`.
    fn fitting(width: f32) -> Vec<Column> {
        let mut shown = vec![Column::Quantity, Column::Name];
        let taken = |c: Column| c.width().unwrap_or(NAME_MIN_WIDTH) + COLUMN_GAP;
        let mut left = width - MENU_WIDTH - shown.iter().map(|c| taken(*c)).sum::<f32>();
        for column in [
            Column::Owned,
            Column::Price,
            Column::Cost,
            Column::Type,
            Column::Rarity,
            Column::Set,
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
    /// covering how many are owned or the menu.
    fn fit_preview(shown: &[Column]) -> bool {
        let room: f32 = (shown.iter())
            .filter(|c| !matches!(c, Column::Quantity | Column::Owned))
            .filter_map(|c| c.width())
            .map(|width| width + COLUMN_GAP)
            .sum();
        room >= PREVIEW_GAP + PREVIEW_WIDTH
    }

    /// The name takes what's left.
    fn width(self) -> Option<f32> {
        Some(match self {
            Column::Quantity => 68.,
            Column::Name => return None,
            Column::Cost => 104.,
            Column::Type => 180.,
            Column::Set => 44.,
            Column::Rarity => 76.,
            Column::Price => 64.,
            Column::Owned => 44.,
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
            Column::Price => "Price",
            Column::Owned => "Owned",
        }
    }

    fn sort(self) -> Option<SortBy> {
        Some(match self {
            Column::Quantity => SortBy::Quantity,
            Column::Name => SortBy::Name,
            Column::Cost => SortBy::ManaValue,
            Column::Type => SortBy::Type,
            Column::Rarity => SortBy::Rarity,
            Column::Price => SortBy::Price,
            Column::Set | Column::Owned => return None,
        })
    }

    /// An empty cell.
    fn cell(self) -> Div {
        let cell = div().min_w_0();
        let cell = match self.width() {
            Some(width) => cell.w(px(width)).flex_none(),
            None => cell.flex_1(),
        };
        match self {
            Column::Price => cell.flex().justify_end(),
            Column::Quantity | Column::Owned => cell.flex().justify_center(),
            _ => cell,
        }
    }
}

/// The button at the end of the table's rows.
const MENU_WIDTH: f32 = 22.;

impl DeckEditor {
    pub(super) fn render_cards(&self, page: &Rc<DeckPage>, cx: &mut Context<Self>) -> AnyElement {
        if page.list.cards.is_empty() {
            return super::empty(
                "This deck is empty",
                "Search for cards on the right to add them, or replace the deck from a pasted list.",
                cx,
            )
            .into_any_element();
        }
        match self.view.layout {
            Layout::Table => self.render_table(page, cx),
            Layout::Stacks => self.render_stacks(page, cx),
            Layout::Grid => self.render_grid(page, cx),
        }
    }

    /// How wide the cards can be together.
    fn cards_width(&self) -> f32 {
        f32::from(self.width) - SIDEBAR_WIDTH - 2. * PADDING
    }

    fn sections(&self, page: &DeckPage, cx: &App) -> Vec<Section> {
        let market = Preferences::current(cx).marketplace;
        arrange(&page.list.cards, self.view.group, self.view.sort, market)
    }

    fn render_grid(&self, page: &Rc<DeckPage>, cx: &mut Context<Self>) -> AnyElement {
        let (columns, tile) = tiles(self.cards_width());
        let mut lines = Vec::new();
        for section in self.sections(page, cx) {
            lines.push(Line::Board(section.board, section.copies));
            for group in &section.groups {
                lines.extend(GroupTitle::of(group).map(Line::Group));
                lines.extend(group.cards.chunks(columns).map(|c| Line::Tiles(c.to_vec())));
            }
        }
        self.render_lines(lines, tile, page, cx)
    }

    fn render_stacks(&self, page: &Rc<DeckPage>, cx: &mut Context<Self>) -> AnyElement {
        let width = self.cards_width().max(PILE_MIN_WIDTH);
        let columns = ui::columns(width, PILE_MIN_WIDTH, PILE_GAP);
        let pile = ui::column_width(width, columns, PILE_GAP).min(PILE_MAX_WIDTH);
        let card = pile - GUTTER;
        let mut lines = Vec::new();
        // The commander and the companion go before the main deck's piles: they
        // have few cards for a line of their own.
        let mut before = Vec::new();
        let sections = self.sections(page, cx);
        let has_main = sections.iter().any(|s| s.board == Board::Main);
        for section in sections {
            if has_main && matches!(section.board, Board::Commander | Board::Companion) {
                let title = GroupTitle {
                    label: section.board.display_name().into(),
                    kind: None,
                    copies: section.copies,
                };
                let cards = section.groups.into_iter().flat_map(|g| g.cards);
                before.push((Some(title), cards.collect()));
                continue;
            }
            lines.push(Line::Board(section.board, section.copies));
            let groups = (section.groups.into_iter()).map(|g| (GroupTitle::of(&g), g.cards));
            let groups = match section.board {
                Board::Main => before.drain(..).chain(groups).collect(),
                _ => groups.collect(),
            };
            let mut piles = piles(groups, card * CARD_ASPECT).into_iter();
            loop {
                let line: Vec<Vec<Pile>> = piles.by_ref().take(columns).collect();
                if line.is_empty() {
                    break;
                }
                lines.push(Line::Piles(line));
            }
        }
        self.render_lines(lines, px(card), page, cx)
    }

    fn render_table(&self, page: &Rc<DeckPage>, cx: &mut Context<Self>) -> AnyElement {
        let mut lines = Vec::new();
        for section in self.sections(page, cx) {
            lines.push(Line::Board(section.board, section.copies));
            for group in &section.groups {
                lines.extend(GroupTitle::of(group).map(Line::Group));
                lines.extend(group.cards.iter().map(|&ix| Line::Row(ix)));
            }
        }
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(self.render_table_header(cx))
            .child(self.render_lines(lines, px(0.), page, cx))
            .into_any_element()
    }

    /// Only the visible lines are drawn: a big deck has more images than are
    /// kept decoded. `card` is how wide a card is.
    fn render_lines(
        &self,
        lines: Vec<Line>,
        card: Pixels,
        page: &Rc<DeckPage>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sizes = (lines.iter())
            .map(|line| size(self.width, line_height(line, card)))
            .collect();
        let page = page.clone();
        let lines = div()
            .id("deck-lines")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .relative()
            .on_scroll(cx.listener(|this, _, _, cx| this.set_hovered(None, cx)))
            .child(
                v_virtual_list(
                    cx.entity(),
                    "deck-lines-list",
                    Rc::new(sizes),
                    move |this, visible, _, cx| {
                        let lines = &lines[visible];
                        let images = lines.iter().map(|line| match line {
                            Line::Piles(columns) => {
                                columns.iter().flatten().map(|p| p.cards.len()).sum()
                            }
                            Line::Tiles(cards) => cards.len(),
                            _ => 0,
                        });
                        // Twice that, for those just out of view.
                        let images = 2 * images.sum::<usize>();
                        this.decoded
                            .update(cx, |decoded, _| decoded.reserve(images));
                        let checks = Checks::new(&page);
                        (lines.iter())
                            .map(|line| this.render_line(line, card, &page, &checks, cx))
                            .collect()
                    },
                )
                .track_scroll(&self.scroll)
                .size_full(),
            )
            .vertical_scrollbar(&self.scroll)
            .test_support()
            .into_any_element();
        fading(lines, cx)
    }

    fn render_line(
        &self,
        line: &Line,
        card: Pixels,
        page: &DeckPage,
        checks: &Checks,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row = div().w_full().h(line_height(line, card)).px(px(PADDING));
        match line {
            Line::Board(board, copies) => row.pt_3().child(board_title(*board, *copies, cx)),
            Line::Group(title) => row.pt_1().child(group_title(title, cx)),
            Line::Tiles(cards) => row
                .flex()
                .gap(px(TILE_GAP))
                .children((cards.iter()).map(|&ix| self.render_tile(ix, card, page, checks, cx))),
            Line::Piles(columns) => {
                let columns = columns.iter().map(|piles| {
                    let piles: Vec<AnyElement> = (piles.iter())
                        .map(|pile| self.render_pile(pile, card, page, checks, cx))
                        .collect();
                    v_flex().flex_none().gap(px(PILE_GAP)).children(piles)
                });
                row.flex()
                    .items_start()
                    .gap(px(PILE_GAP))
                    .children(columns.collect::<Vec<_>>())
            }
            Line::Row(ix) => row.child(self.render_table_row(*ix, page, checks, cx)),
        }
        .into_any_element()
    }

    fn render_pile(
        &self,
        pile: &Pile,
        width: Pixels,
        page: &DeckPage,
        checks: &Checks,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let last = pile.cards.len() - 1;
        let height = f32::from(width) * CARD_ASPECT;
        let title = pile.title.as_ref().map(|title| group_title(title, cx));
        let cards = (pile.cards.iter().enumerate())
            .map(|(at, &ix)| {
                let covered = at < last;
                h_flex()
                    .absolute()
                    .top(px(STRIP * at as f32))
                    .left_0()
                    .items_start()
                    .child(self.render_copies(&page.list.cards[ix], checks, cx))
                    .child(self.render_piled(ix, width, covered, page, cx))
            })
            .collect::<Vec<_>>();
        v_flex()
            .w(width + px(GUTTER))
            .child(div().h(px(pile.head)).pt_1().children(title))
            .child(
                div()
                    .relative()
                    .h(px(STRIP * last as f32 + height))
                    .children(cards),
            )
            .into_any_element()
    }

    /// Left of a card in a pile: how many copies there are, which opens its
    /// menu.
    fn render_copies(
        &self,
        card: &DeckCard,
        checks: &Checks,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let problems = checks.problems(card);
        let color = match &problems {
            Some(_) => theme.danger,
            None => theme.foreground,
        };
        v_flex()
            .w(px(GUTTER))
            .h(px(STRIP))
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(1.))
            .child(
                Button::new(ElementId::Name(format!("menu-{}", row_id(card)).into()))
                    .ghost()
                    .xsmall()
                    .h(px(18.))
                    .when_some(problems, |s, problems| s.tooltip(problems))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color)
                            .child(card.quantity.to_string()),
                    )
                    .dropdown_menu(card_menu(card, cx)),
            )
            .children(finish_dot(card))
            .into_any_element()
    }

    /// A card in a pile, `covered` up to its name by the next one.
    fn render_piled(
        &self,
        ix: usize,
        width: Pixels,
        covered: bool,
        page: &DeckPage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let card = &page.list.cards[ix];
        let hovered = self.hovered.as_ref() == Some(&card.slot());
        let preview = (card.card.as_ref())
            .filter(|_| hovered && covered)
            .map(|card| self.render_preview(card, cx));
        let steps = hovered.then(|| self.render_steps(card, cx));
        let ring = hovered || self.selected.as_deref() == Some(card.card_id.as_str());
        let face = self.render_face(card, width, cx);
        let theme = cx.theme();
        let steps = steps.map(|steps| {
            h_flex()
                .absolute()
                .top(px(4.))
                .right(px(4.))
                .gap(px(1.))
                .rounded(theme.radius)
                .bg(theme.background)
                .shadow_xs()
                .children(steps)
        });
        let ring_color = theme.ring;
        let visible = match covered {
            true => px(STRIP),
            false => width * CARD_ASPECT,
        };
        self.card_element("tile", card, cx)
            .relative()
            .flex_none()
            .w(width)
            .h(visible)
            .child(face.when(ring, |s| s.border_color(ring_color)))
            .children(steps)
            .children(preview)
            .test_support()
            .context_menu(card_menu(card, cx))
            .into_any_element()
    }

    /// A card's image, or its name if the catalog doesn't have it.
    fn render_face(&self, card: &DeckCard, width: Pixels, cx: &mut App) -> Div {
        match &card.card {
            Some(summary) => card_grid::face(summary, width, &self.images, &self.decoded, cx),
            None => div()
                .w(width)
                .h(width * CARD_ASPECT)
                .p_3()
                .rounded(width * 0.045)
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().muted)
                .text_sm()
                .child(card_name(card)),
        }
    }

    /// What a card is drawn in: clicking it opens it, and it's the hovered one
    /// while the pointer is on it.
    fn card_element(
        &self,
        name: &str,
        card: &DeckCard,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        let slot = card.slot();
        let (moved_slot, left_slot) = (slot.clone(), slot.clone());
        div()
            .id(ElementId::Name(format!("{name}-{}", row_id(card)).into()))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_card(slot.card_id.clone(), Some(slot.clone()), cx)
            }))
            .on_mouse_move(
                cx.listener(move |this, _, _, cx| this.set_hovered(Some(moved_slot.clone()), cx)),
            )
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                // The pointer may be on another one already.
                if !hovered && this.hovered.as_ref() == Some(&left_slot) {
                    this.set_hovered(None, cx);
                }
            }))
    }

    /// A card of the grid: its image over what a row of the table has.
    fn render_tile(
        &self,
        ix: usize,
        width: Pixels,
        page: &DeckPage,
        checks: &Checks,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let card = &page.list.cards[ix];
        let ring = self.hovered.as_ref() == Some(&card.slot())
            || self.selected.as_deref() == Some(card.card_id.as_str());
        let face = self.render_face(card, width, cx);
        let ring_color = cx.theme().ring;
        let [remove, add] = self.render_steps(card, cx);
        v_flex()
            .w(width)
            .flex_none()
            .child(
                self.card_element("tile", card, cx)
                    .relative()
                    .child(face.when(ring, |s| s.border_color(ring_color)))
                    .children(finish_chip(card).map(|chip| {
                        div()
                            .absolute()
                            .bottom(px(8.))
                            .left(px(8.))
                            .child(chip.shadow_sm())
                    }))
                    .test_support()
                    .context_menu(card_menu(card, cx)),
            )
            .child(
                h_flex()
                    .h(px(TILE_FOOTER))
                    .gap(px(2.))
                    .text_sm()
                    .child(render_quantity(card, remove, add))
                    .child(div().flex_1())
                    .children(checks.render_problems(card, cx))
                    .child(checks.render_owned(card, page, cx))
                    .child(self.render_menu(card, cx)),
            )
            .into_any_element()
    }

    /// The image of a row's card while it's hovered.
    fn row_preview(&self, card: &DeckCard, cx: &mut App) -> Option<AnyElement> {
        (card.card.as_ref())
            .filter(|_| self.hovered.as_ref() == Some(&card.slot()))
            .map(|card| self.render_preview(card, cx))
    }

    /// A line of the table, still empty.
    fn row_element(&self, card: &DeckCard, cx: &mut Context<Self>) -> gpui_kit::Stateful<Div> {
        let selected = self.selected.as_deref() == Some(card.card_id.as_str());
        let row = self.card_element("row", card, cx);
        let theme = cx.theme();
        row.relative()
            .flex()
            .items_center()
            .h(px(ROW_HEIGHT))
            .rounded(theme.radius)
            .text_sm()
            .when(selected, |s| s.bg(theme.secondary))
            .hover(|s| s.bg(theme.secondary_hover))
    }

    /// A card's name with its finish and what's wrong with it.
    fn render_name(&self, card: &DeckCard, checks: &Checks, cx: &App) -> Div {
        let problems = checks.render_problems(card, cx);
        h_flex()
            .flex_1()
            .min_w_0()
            .gap_2()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(problems.is_some(), |s| s.text_color(cx.theme().danger))
                    .child(card_name(card)),
            )
            .children(finish_chip(card))
            .child(div().flex_1())
            .children(problems)
    }

    fn render_table_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let sort = self.view.sort;
        let cells = Column::fitting(self.cards_width() - 2. * COLUMN_GAP)
            .into_iter()
            .map(|column| {
                let Some(by) = column.sort() else {
                    return column.cell().child(column.label()).into_any_element();
                };
                let sorted = sort.by == by;
                let arrow = match sort.descending {
                    true => IconName::ArrowDown,
                    false => IconName::ArrowUp,
                };
                let foreground = cx.theme().foreground;
                column
                    .cell()
                    .child(
                        h_flex()
                            .id(ElementId::Name(format!("sort-{}", column.label()).into()))
                            .gap(px(2.))
                            .cursor_pointer()
                            .hover(|s| s.text_color(foreground))
                            .when(sorted, |s| s.text_color(foreground))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let sort = this.view.sort.pick(by);
                                this.set_view(View { sort, ..this.view }, window, cx)
                            }))
                            .child(column.label())
                            .children(sorted.then(|| Icon::new(arrow).size(px(12.))))
                            .test_support(),
                    )
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        let theme = cx.theme();
        h_flex()
            .flex_none()
            .h(px(ROW_HEIGHT))
            .px(px(PADDING + COLUMN_GAP))
            .gap(px(COLUMN_GAP))
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.muted_foreground)
            .children(cells)
            .child(div().w(px(MENU_WIDTH)).flex_none())
            .into_any_element()
    }

    fn render_table_row(
        &self,
        ix: usize,
        page: &DeckPage,
        checks: &Checks,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let card = &page.list.cards[ix];
        let summary = card.card.as_ref();
        let [remove, add] = self.render_steps(card, cx);
        let mut quantity = Some(render_quantity(card, remove, add));
        let muted = cx.theme().muted_foreground;
        let columns = Column::fitting(self.cards_width() - 2. * COLUMN_GAP);
        let mut preview = self.row_preview(card, cx);
        // Without room for it there, it's beside the row.
        let mut beside_name = preview.take_if(|_| Column::fit_preview(&columns));
        let cells = columns
            .into_iter()
            .map(|column| {
                let cell = column.cell();
                let muted_text = |text: String| div().truncate().text_color(muted).child(text);
                match column {
                    Column::Quantity => cell.children(quantity.take()),
                    Column::Name => (self.render_name(card, checks, cx))
                        .relative()
                        .children(beside_name.take()),
                    Column::Cost => cell.overflow_hidden().children(render_cost(card, cx)),
                    Column::Type => {
                        cell.children(summary.and_then(|c| c.type_line.clone()).map(muted_text))
                    }
                    Column::Set => {
                        cell.children(summary.map(|c| muted_text(c.set_code.to_uppercase())))
                    }
                    Column::Rarity => {
                        cell.children(summary.map(|c| muted_text(text::capitalized(&c.rarity))))
                    }
                    Column::Price => match card.unit_price(Preferences::current(cx).marketplace) {
                        Some(price) => cell.child(Label::new(ui::price(price, cx))),
                        None => cell.child(muted_text("—".into())),
                    },
                    Column::Owned => cell.child(checks.render_owned(card, page, cx)),
                }
            })
            .collect::<Vec<_>>();
        self.row_element(card, cx)
            .px(px(COLUMN_GAP))
            .gap(px(COLUMN_GAP))
            .children(preview)
            .children(cells)
            .child(
                h_flex()
                    .w(px(MENU_WIDTH))
                    .flex_none()
                    .justify_end()
                    .child(self.render_menu(card, cx)),
            )
            .test_support()
            .context_menu(card_menu(card, cx))
            .into_any_element()
    }

    /// The hovered card, to the right of what it's put in, and inside the
    /// window. Beside a row it's over the sidebar rather than other rows.
    fn render_preview(&self, card: &CardSummary, cx: &mut App) -> AnyElement {
        let width = px(PREVIEW_WIDTH);
        let picture = card_grid::face(card, width, &self.images, &self.decoded, cx);
        div()
            .absolute()
            .left_full()
            .top_1_2()
            .child(deferred(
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
            .into_any_element()
    }

    /// The buttons that remove and add a copy.
    fn render_steps(&self, card: &DeckCard, cx: &mut Context<Self>) -> [AnyElement; 2] {
        [
            ("dec", IconName::Minus, "Remove one", -1),
            ("inc", IconName::Plus, "Add one", 1),
        ]
        .map(|(id, icon, tip, delta)| {
            let slot = card.slot();
            ui::icon_button(
                ElementId::Name(format!("{id}-{}", row_id(card)).into()),
                icon,
            )
            .tooltip(tip)
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.add(slot.clone(), delta, window, cx)
            }))
            .into_any_element()
        })
    }

    fn render_menu(&self, card: &DeckCard, cx: &mut Context<Self>) -> AnyElement {
        ui::icon_button(
            ElementId::Name(format!("menu-{}", row_id(card)).into()),
            IconName::Ellipsis,
        )
        .dropdown_menu(card_menu(card, cx))
        .into_any_element()
    }
}

/// How many tiles fit side by side in `width`, and how wide they are.
pub(super) fn tiles(width: f32) -> (usize, Pixels) {
    let width = width.max(TILE_MIN_WIDTH);
    let columns = ui::columns(width, TILE_MIN_WIDTH, TILE_GAP);
    (columns, px(ui::column_width(width, columns, TILE_GAP)))
}

/// `card` is how wide a card is.
fn line_height(line: &Line, card: Pixels) -> Pixels {
    let card = card * CARD_ASPECT;
    match line {
        Line::Board(..) => px(BOARD_TITLE_HEIGHT),
        Line::Group(_) => px(GROUP_TITLE_HEIGHT),
        Line::Tiles(_) => card + px(TILE_FOOTER + TILE_GAP),
        Line::Piles(columns) => {
            let heights = columns.iter().map(|c| column_height(c, card.into()));
            px(heights.fold(0., f32::max) + PILE_GAP)
        }
        Line::Row(_) => px(ROW_HEIGHT),
    }
}

/// Sets the ids of a card's elements apart from other cards'.
fn row_id(card: &DeckCard) -> String {
    let id = format!("{}-{}", card.board.as_str(), card.card_id);
    match card.finish {
        Finish::Nonfoil => id,
        finish => format!("{id}-{}", finish.as_str()),
    }
}

fn card_name(card: &DeckCard) -> String {
    card.card
        .as_ref()
        .map_or_else(|| "Unknown card".to_string(), |c| c.name.clone())
}

/// How many copies there are, between the buttons that change it.
fn render_quantity(card: &DeckCard, remove: AnyElement, add: AnyElement) -> Div {
    h_flex()
        .flex_none()
        .gap(px(2.))
        .child(remove)
        .child(
            div()
                .min_w(px(18.))
                .flex_none()
                .text_center()
                .font_weight(FontWeight::SEMIBOLD)
                .child(card.quantity.to_string()),
        )
        .child(add)
}

fn render_cost(card: &DeckCard, cx: &App) -> Option<impl IntoElement + use<>> {
    let cost = card.card.as_ref()?.mana_cost.as_deref()?;
    (!cost.is_empty()).then(|| mana::mana_cost(cost, cx))
}

/// The colors of a foil's shine, and the ink on it.
fn finish_colors(card: &DeckCard) -> Option<(gpui_kit::Background, gpui_kit::Rgba)> {
    let (from, to) = match card.finish {
        Finish::Nonfoil => return None,
        Finish::Foil => (rgb(0xa5e3f0), rgb(0xf0b8dc)),
        Finish::Etched => (rgb(0xf0dda5), rgb(0xd3b98c)),
    };
    let shine = linear_gradient(110., linear_color_stop(from, 0.), linear_color_stop(to, 1.));
    Some((shine, rgb(0x2b2435)))
}

/// Says that a card is foil or etched.
fn finish_chip(card: &DeckCard) -> Option<Div> {
    let (shine, ink) = finish_colors(card)?;
    let label = match card.finish {
        Finish::Etched => "Etched",
        _ => "Foil",
    };
    let chip = div()
        .flex_none()
        .px(px(5.))
        .rounded(px(4.))
        .bg(shine)
        .text_size(px(10.))
        .line_height(px(15.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(Label::new(label).text_color(ink));
    Some(chip)
}

/// [`finish_chip`] where there's no room for words.
fn finish_dot(card: &DeckCard) -> Option<AnyElement> {
    let (shine, _) = finish_colors(card)?;
    let name = card.finish.display_name();
    let dot = div()
        .id(ElementId::Name(format!("finish-{}", row_id(card)).into()))
        .w(px(14.))
        .h(px(5.))
        .rounded_full()
        .bg(shine)
        .tooltip(move |window, cx| Tooltip::new(name).build(window, cx))
        .test_support();
    Some(dot.into_any_element())
}

fn board_title(board: Board, copies: u32, cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .gap_2()
        .items_baseline()
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(board.display_name()),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(copies.to_string()),
        )
}

fn group_title(title: &GroupTitle, cx: &App) -> Div {
    let (muted, foreground) = (cx.theme().muted_foreground, cx.theme().foreground);
    h_flex()
        .gap(px(6.))
        .pb(px(2.))
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(muted)
        .children(
            title
                .kind
                .and_then(|kind| type_symbol(kind, 16., foreground)),
        )
        .child({
            let text = format!("{} ({})", title.label, title.copies);
            Label::new(text.clone())
                .id(ElementId::Name(format!("group-{text}").into()))
                .min_w_0()
                .truncate()
                .text_color(muted)
        })
}

/// What's known of a deck's cards by comparing them with the collection and
/// the format.
struct Checks<'a> {
    /// Copies of each Oracle card across the counted boards.
    need: HashMap<&'a str, u32>,
    /// Legality messages by printing, or by Oracle card.
    problems: HashMap<&'a str, Vec<&'a str>>,
}

impl<'a> Checks<'a> {
    fn new(page: &'a DeckPage) -> Self {
        let mut need: HashMap<&str, u32> = HashMap::new();
        for c in page.list.cards.iter().filter(|c| c.board != Board::Maybe) {
            *need.entry(c.oracle_id.as_str()).or_default() += c.quantity;
        }
        let mut problems: HashMap<&str, Vec<&str>> = HashMap::new();
        for issue in &page.issues {
            if let Some(key) = issue.card_id.as_deref().or(issue.oracle_id.as_deref()) {
                problems.entry(key).or_default().push(&issue.message);
            }
        }
        Self { need, problems }
    }

    /// What's wrong with the card, if something is.
    fn problems(&self, card: &DeckCard) -> Option<SharedString> {
        let messages = (self.problems.get(card.card_id.as_str()))
            .or_else(|| self.problems.get(card.oracle_id.as_str()))?;
        Some(messages.join("\n").into())
    }

    /// A mark that tells what's wrong with the card, if something is.
    fn render_problems(&self, card: &DeckCard, cx: &App) -> Option<AnyElement> {
        let tip = self.problems(card)?;
        Some(
            div()
                .id(ElementId::Name(format!("issue-{}", row_id(card)).into()))
                .flex_none()
                .text_color(cx.theme().danger)
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .child(IconName::TriangleAlert)
                .into_any_element(),
        )
    }

    /// How many of the copies the deck needs are in the collection.
    fn render_owned(&self, card: &DeckCard, page: &DeckPage, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let owned = page.owned.get(&card.oracle_id).copied().unwrap_or(0);
        let needed = (self.need.get(card.oracle_id.as_str()))
            .copied()
            .unwrap_or(card.quantity)
            .max(1);
        let (fg, bg) = if owned >= needed {
            (theme.success, theme.success.opacity(0.12))
        } else if owned > 0 {
            (theme.warning, theme.warning.opacity(0.14))
        } else {
            (theme.muted_foreground, theme.muted)
        };
        let (label, tip) = if card.board == Board::Maybe {
            (owned.to_string(), format!("You own {owned}"))
        } else {
            (
                format!("{owned}/{needed}"),
                format!("You own {owned} of the {needed} this deck uses"),
            )
        };
        let tip = SharedString::from(tip);
        div()
            .id(ElementId::Name(format!("owned-{}", row_id(card)).into()))
            .flex_none()
            .w(px(44.))
            .py(px(1.))
            .rounded(px(4.))
            .bg(bg)
            .text_color(fg)
            .text_xs()
            .text_center()
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .child(label)
            .into_any_element()
    }
}

/// Builds a card's menu, for its button and for a right click on it.
fn card_menu(
    card: &DeckCard,
    cx: &Context<DeckEditor>,
) -> impl Fn(PopupMenu, &mut gpui_kit::Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    let this = cx.entity().downgrade();
    let card = card.clone();
    move |menu, _, _| row_menu(menu, &this, &card)
}

/// What can be done with a card: move it between boards, change its finish,
/// remove it.
fn row_menu(menu: PopupMenu, this: &WeakEntity<DeckEditor>, card: &DeckCard) -> PopupMenu {
    let item = |label: String, to: Board, quantity: u32| {
        let this = this.clone();
        let card = card.clone();
        PopupMenuItem::new(label).on_click(move |_, window, cx| {
            let _ = this.update(cx, |this, cx| this.move_to(&card, to, quantity, window, cx));
        })
    };
    let mut menu = menu;
    for to in [
        Board::Main,
        Board::Sideboard,
        Board::Maybe,
        Board::Commander,
        Board::Companion,
    ] {
        if to == card.board {
            continue;
        }
        let name = match to {
            Board::Main => "main deck",
            Board::Sideboard => "sideboard",
            Board::Maybe => "maybeboard",
            Board::Commander => "commander",
            Board::Companion => "companion",
        };
        if card.quantity > 1 && matches!(to, Board::Main | Board::Sideboard) {
            menu = menu.item(item(format!("Move one to {name}"), to, 1));
            menu = menu.item(item(format!("Move all to {name}"), to, card.quantity));
        } else {
            menu = menu.item(item(format!("Move to {name}"), to, card.quantity));
        }
    }
    let remove = {
        let this = this.clone();
        let card = card.clone();
        PopupMenuItem::new("Remove from deck").on_click(move |_, window, cx| {
            let _ = this.update(cx, |this, cx| this.remove(&card, window, cx));
        })
    };
    let finishes = card.finishes.iter().filter(|f| **f != card.finish);
    for (ix, &finish) in finishes.enumerate() {
        if ix == 0 {
            menu = menu.separator();
        }
        let item = |label: String, quantity: u32| {
            let this = this.clone();
            let card = card.clone();
            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.set_finish(&card, finish, quantity, window, cx)
                });
            })
        };
        let name = finish.display_name().to_lowercase();
        if card.quantity > 1 {
            menu = menu.item(item(format!("Make one {name}"), 1));
            menu = menu.item(item(format!("Make all {name}"), card.quantity));
        } else {
            menu = menu.item(item(format!("Make {name}"), 1));
        }
    }
    menu.separator().item(remove)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARD: f32 = 250.;

    /// How many cards each pile has, by column.
    fn piled(groups: &[usize]) -> Vec<Vec<usize>> {
        let title = || GroupTitle {
            label: "Lands".into(),
            kind: None,
            copies: 1,
        };
        let groups = (groups.iter()).map(|&n| (Some(title()), (0..n).collect()));
        let columns = piles(groups.collect(), CARD);
        for column in &columns {
            let tallest = GROUP_TITLE_HEIGHT + STRIP * (MAX_PILE - 1) as f32 + CARD;
            assert!(column_height(column, CARD) <= tallest);
        }
        (columns.iter())
            .map(|piles| piles.iter().map(|p| p.cards.len()).collect())
            .collect()
    }

    #[test]
    fn big_groups_are_split_evenly() {
        assert_eq!(piled(&[15]), [[15]]);
        assert_eq!(piled(&[16]), [[8], [8]]);
        assert_eq!(piled(&[31, 14]), [[11], [11], [9], [14]]);
        assert_eq!(piled(&[]), Vec::<Vec<usize>>::new());
    }

    #[test]
    fn small_groups_share_a_column() {
        assert_eq!(piled(&[2, 3, 1]), [vec![2, 3], vec![1]]);
        assert_eq!(piled(&[14, 1, 1]), [vec![14], vec![1, 1]]);
    }

    #[test]
    fn the_table_drops_columns_when_narrow() {
        assert_eq!(Column::fitting(1000.).len(), Column::ALL.len());
        assert!(Column::fitting(239.) == [Column::Quantity, Column::Name]);
        let needs = |columns: &[Column]| {
            let widths = columns.iter().map(|c| c.width().unwrap_or(NAME_MIN_WIDTH));
            widths.map(|w| w + COLUMN_GAP).sum::<f32>() + MENU_WIDTH
        };
        for width in 240..1000 {
            let width = width as f32;
            assert!(needs(&Column::fitting(width)) <= width, "{width}");
        }
    }
}

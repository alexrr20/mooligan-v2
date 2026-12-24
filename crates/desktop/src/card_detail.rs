//! The card detail side panel: one printing's image, rules text, set info,
//! prices and legality, plus the list of other printings. With user data, it
//! also shows (and changes) how many copies are owned and which groups they
//! are in, adds the card to a deck, and, when opened from a deck, edits that deck slot. Signed in, it
//! lists the friends who have the card. Below the
//! printing info, an animated chart shows the printing's price history.
//!
//! The panel scrolls as a virtualized `list`: item 0 is everything above the
//! printings, then one item per printing. Staples like Sol Ring have well
//! over a hundred printings, and laying all of them out on every scroll frame
//! made scrolling stutter; now only the rows on screen are rendered.

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, h_flex, label::Label, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, App, AppContext as _, Context, ElementId, Entity,
    EventEmitter, FontWeight, InteractiveElement as _, IntoElement, ListAlignment, ListState,
    MouseMoveEvent, ParentElement as _, Pixels, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, Window, div, img, list, px,
};
use mooligan_core::cards::{CardDetail, CardFace};
use mooligan_core::collection::{CollectionEntry, Slot};
use mooligan_core::decks::{self, DeckCard, DeckSummary};
use mooligan_core::friends::Owner;
use mooligan_core::groups::{GroupSummary, Kind};
use mooligan_core::model::format::{self, Status};
use mooligan_core::model::{Board, CardSummary, Condition, Currency, Finish, Marketplace};
use mooligan_core::prices::{PricePoint, PriceSeries};

use crate::card_grid::CARD_ASPECT;
use crate::catalog::{CardPage, Catalog};
use crate::dialogs;
use crate::friends::Friends;
use crate::image_cache::{ImageKey, ImageSize, ImageState, ImageStore, LruImageCache};
use crate::mana;
use crate::preferences::{self, Preferences};
use crate::price_chart::{self, ChartBounds, PriceChart};
use crate::ui::{self, money};
use crate::user_data::{Revision, UserData, run, write_in};

pub const PANEL_WIDTH: f32 = 440.;
const PADDING: f32 = 16.;
/// Approximate height of one printing row (plus its gap): a hint so the
/// scrollbar is sized right before rows are measured.
const PRINTING_ROW_HEIGHT: f32 = 32.;
/// Extra height rendered above and below the visible area while scrolling.
const OVERDRAW: f32 = 200.;
/// How long the price chart takes to draw itself in.
const CHART_ANIMATION: Duration = Duration::from_millis(900);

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

/// The deck slot the panel was opened from (deck editor rows).
#[derive(Clone, PartialEq)]
pub struct DeckSlot {
    pub deck_id: String,
    pub slot: decks::Slot,
}

/// The user's data about the shown card.
#[derive(Default)]
struct Owned {
    /// The printing it was loaded for, which may be the one shown before.
    card_id: String,
    /// Every collection entry of the card (any printing).
    entries: Vec<CollectionEntry>,
    decks: Vec<DeckSummary>,
    groups: Vec<GroupSummary>,
    /// Where copies of the shown printing are: the group, and the pile's
    /// copies there.
    in_groups: Vec<(GroupSummary, Slot, u32)>,
    /// Name of the context deck and what's in the context slot.
    slot: Option<(String, Option<DeckCard>)>,
}

pub struct CardDetailView {
    catalog: Catalog,
    user: Option<UserData>,
    slot: Option<DeckSlot>,
    owned: Option<Owned>,
    owned_load: Option<Task<()>>,
    revision: Revision,
    friends: Option<Entity<Friends>>,
    /// Friends who have the shown card, most copies first.
    owners: Vec<Owner>,
    owners_load: Option<Task<()>>,
    friends_revision: u64,
    foil: bool,
    add_board: Board,
    card_id: String,
    state: State,
    /// Which face's image is shown, for cards whose faces have their own.
    face: usize,
    /// The price series picked in the chart. Kept across cards; when a card
    /// lacks it the chart shows the marketplace's first series instead.
    price_series: Option<(Currency, Finish)>,
    /// How far back the chart goes. Kept across cards.
    price_period: PricePeriod,
    /// The chart point under the mouse (an index into the period's points).
    price_hover: Option<usize>,
    chart_bounds: ChartBounds,
    load: Option<Task<()>>,
    /// Scroll state of the panel body: the card itself, then its printings.
    list: ListState,
    images: Entity<ImageStore>,
    decoded: Entity<LruImageCache>,
}

impl EventEmitter<DetailEvent> for CardDetailView {}

impl CardDetailView {
    pub fn new(
        catalog: Catalog,
        user: Option<UserData>,
        friends: Option<Entity<Friends>>,
        decoded: Entity<LruImageCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        let images = ImageStore::global(cx);
        if let Some(friends) = &friends {
            cx.observe(friends, |this: &mut Self, friends, cx| {
                let revision = friends.read(cx).revision();
                if revision != this.friends_revision {
                    this.friends_revision = revision;
                    this.load_owners(cx);
                }
            })
            .detach();
        }
        let friends_revision = friends.as_ref().map_or(0, |f| f.read(cx).revision());
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        // The chart goes back to the marketplace's prices.
        preferences::on_marketplace(cx, |this: &mut Self, cx| {
            this.price_series = None;
            this.price_hover = None;
            this.list.remeasure_items(0..1);
            cx.notify();
        })
        .detach();
        if user.is_some() {
            cx.observe(&Revision::global(cx), |this: &mut Self, revision, cx| {
                let current = *revision.read(cx);
                if current != this.revision {
                    this.revision = current;
                    this.load_owned(cx);
                }
            })
            .detach();
        }
        Self {
            catalog,
            user,
            slot: None,
            owned: None,
            owned_load: None,
            revision: Revision::current(cx),
            friends,
            owners: Vec::new(),
            owners_load: None,
            friends_revision,
            foil: false,
            add_board: Board::Main,
            card_id: String::new(),
            state: State::Loading,
            face: 0,
            price_series: None,
            price_period: PricePeriod::Days90,
            price_hover: None,
            chart_bounds: ChartBounds::default(),
            load: None,
            list: ListState::new(0, ListAlignment::Top, px(OVERDRAW)),
            images,
            decoded,
        }
    }

    /// Show a card, opened from deck slot `slot` (or from anywhere else).
    pub fn show_in(&mut self, id: &str, slot: Option<DeckSlot>, cx: &mut Context<Self>) {
        if slot != self.slot {
            self.slot = slot;
            self.load_owned(cx);
        }
        self.show(id, cx);
    }

    pub fn show(&mut self, id: &str, cx: &mut Context<Self>) {
        if id == self.card_id && !matches!(self.state, State::Failed(_)) {
            return;
        }
        self.card_id = id.to_string();
        self.face = 0;
        self.price_hover = None;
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
                // Those of the previous card.
                this.owners.clear();
                // Back to the top, and remeasure: the new card's rows differ.
                match &this.state {
                    State::Loaded(page) => this.list.reset_with_uniform_height(
                        1 + page.printings.len(),
                        px(PRINTING_ROW_HEIGHT),
                    ),
                    _ => this.list.reset(0),
                }
                this.load_owned(cx);
                this.load_owners(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Friends' usernames and copies of the shown card, as listed.
    #[cfg(test)]
    pub fn owners(&self) -> Vec<(String, u32)> {
        (self.owners.iter())
            .map(|o| (o.username.clone(), o.copies))
            .collect()
    }

    /// The card shown, which may still be the one before.
    #[cfg(test)]
    pub fn shown(&self) -> Option<&str> {
        match &self.state {
            State::Loaded(page) => Some(&page.card.id),
            _ => None,
        }
    }

    /// Load which friends have the shown card. None while signed out.
    fn load_owners(&mut self, cx: &mut Context<Self>) {
        let signed_in = (self.friends.as_ref()).is_some_and(|f| f.read(cx).signed_in());
        let (Some(user), State::Loaded(page), true) = (self.user.clone(), &self.state, signed_in)
        else {
            self.owners_load = None;
            if !self.owners.is_empty() {
                self.owners.clear();
                self.list.remeasure_items(0..1);
                cx.notify();
            }
            return;
        };
        let oracle_id = page
            .card
            .oracle_id
            .clone()
            .unwrap_or_else(|| page.card.id.clone());
        self.owners_load = Some(run(
            cx,
            move || user.friend_owners(&oracle_id),
            |this, result, cx| {
                this.owners = result.unwrap_or_else(|e| {
                    eprintln!("card detail: can't load friends' copies: {e}");
                    Vec::new()
                });
                // As for the user's own copies: no scrolling.
                this.list.remeasure_items(0..1);
                cx.notify();
            },
        ));
    }

    /// Copies owned, as shown.
    #[cfg(test)]
    pub fn owned(&self) -> u32 {
        let owned = self.owned.as_ref().unwrap();
        owned.entries.iter().map(|e| e.quantity).sum()
    }

    /// Copies of the shown printing in each group.
    #[cfg(test)]
    pub fn in_groups(&self) -> Vec<(String, u32)> {
        let owned = self.owned.as_ref().unwrap();
        (owned.in_groups.iter())
            .map(|(g, _, n)| (g.group.name.clone(), *n))
            .collect()
    }

    #[cfg(test)]
    pub fn scroll(&self) -> &ListState {
        &self.list
    }

    /// Load the user's copies of the shown card, the deck list, and the
    /// context slot.
    fn load_owned(&mut self, cx: &mut Context<Self>) {
        let (Some(user), State::Loaded(page)) = (self.user.clone(), &self.state) else {
            return;
        };
        let oracle_id = page
            .card
            .oracle_id
            .clone()
            .unwrap_or_else(|| page.card.id.clone());
        let card_id = page.card.id.clone();
        let slot = self.slot.clone();
        let asked = slot.clone();
        self.owned_load = Some(run(
            cx,
            move || -> Result<Owned, String> {
                let entries = user.collection_entries(&oracle_id)?;
                let decks = user.list_decks()?;
                let groups = user.groups(&[&card_id])?;
                let mut in_groups = Vec::new();
                for group in &groups.all {
                    let mut piles: Vec<(GroupSummary, Slot, u32)> = (groups.memberships.keys())
                        .map(|pile| (pile, groups.copies(&group.group.id, pile)))
                        .filter(|(_, copies)| *copies > 0)
                        .map(|(pile, copies)| (group.clone(), pile.clone(), copies))
                        .collect();
                    piles.sort_by_key(|(_, pile, _)| pile_order(pile));
                    in_groups.extend(piles);
                }
                let slot = match slot {
                    Some(DeckSlot { deck_id, slot }) => user.deck(&deck_id)?.map(|list| {
                        let mut printing = (list.cards.into_iter())
                            .filter(|c| c.board == slot.board && c.card_id == slot.card_id)
                            .collect::<Vec<_>>();
                        let ix = (printing.iter())
                            .position(|c| Some(c.finish) == slot.finish)
                            // Of another printing, which may not be made in
                            // the finish the last one had.
                            .or_else(|| {
                                (printing.iter()).position(|c| {
                                    slot.finish.is_none_or(|f| !c.finishes.contains(&f))
                                })
                            });
                        let card = ix.map(|ix| printing.swap_remove(ix));
                        (list.deck.name, card)
                    }),
                    None => None,
                };
                Ok(Owned {
                    card_id,
                    entries,
                    decks,
                    groups: groups.all,
                    in_groups,
                    slot,
                })
            },
            move |this, result, cx| {
                match result {
                    Ok(owned) => {
                        // Not if it was changed meanwhile, to another finish.
                        if this.slot == asked
                            && let (Some(context), Some((_, Some(card)))) =
                                (&mut this.slot, &owned.slot)
                            && context.slot.card_id == card.card_id
                        {
                            context.slot = card.slot();
                        }
                        this.owned = Some(owned);
                    }
                    Err(e) => {
                        eprintln!("card detail: can't load user data: {e}");
                        this.owned = None;
                    }
                }
                // Item 0's height changed. This happens on its own after a sync,
                // so it must not scroll.
                this.list.remeasure_items(0..1);
                cx.notify();
            },
        ));
    }

    /// Add `delta` near-mint copies of the shown printing to the collection.
    fn change_owned(&mut self, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(user) = self.user.clone() else {
            return;
        };
        let mut slot = Slot::new(self.card_id.clone());
        slot.finish = self.finish();
        write_in(
            window,
            cx,
            Revision::collection_changed,
            move || user.collection_add(&slot, delta),
            |_, result, window, cx| {
                if let Err(e) = result {
                    ui::notify_error(e, window, cx);
                }
            },
        );
    }

    fn deck_write(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&UserData) -> Result<String, String> + Send + 'static,
    ) {
        self.write(window, cx, Revision::decks_changed, work);
    }

    /// Run a write in the background, then show its message, if it has one.
    fn write(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        changed: fn(&mut App),
        work: impl FnOnce(&UserData) -> Result<String, String> + Send + 'static,
    ) {
        let Some(user) = self.user.clone() else {
            return;
        };
        write_in(
            window,
            cx,
            changed,
            move || work(&user),
            |_, result, window, cx| match result {
                Ok(message) if !message.is_empty() => {
                    use gpui_kit::component::WindowExt as _;
                    window.push_notification(
                        gpui_kit::component::notification::Notification::success(message),
                        cx,
                    );
                }
                Ok(_) => {}
                Err(e) => ui::notify_error(e, window, cx),
            },
        );
    }

    fn add_to_deck(&mut self, deck: &DeckSummary, window: &mut Window, cx: &mut Context<Self>) {
        let (deck_id, name) = (deck.deck.id.clone(), deck.deck.name.clone());
        let board = self.add_board;
        let slot = decks::Slot {
            finish: self.foil.then_some(Finish::Foil),
            ..decks::Slot::new(board, self.card_id.clone())
        };
        let card_name = match &self.state {
            State::Loaded(page) => page.card.name.clone(),
            _ => String::new(),
        };
        self.deck_write(window, cx, move |user| {
            user.add_to_deck(&deck_id, &slot, 1)?;
            Ok(format!(
                "Added {card_name} to {name} ({})",
                board.display_name().to_lowercase()
            ))
        });
    }

    /// The pile of the shown printing, in the finish picked, that groups of
    /// owned cards take from: the near-mint one if there are several.
    fn owned_pile(&self) -> Option<Slot> {
        let State::Loaded(page) = &self.state else {
            return None;
        };
        let finish = self.finish();
        let entries = &self.owned.as_ref()?.entries;
        (entries.iter())
            .filter(|e| e.card_id == page.card.id && e.finish == finish)
            .min_by_key(|e| e.condition != Condition::NearMint)
            .map(CollectionEntry::slot)
    }

    fn finish(&self) -> Finish {
        if self.foil {
            Finish::Foil
        } else {
            Finish::Nonfoil
        }
    }

    /// Add a copy of the shown printing to a group of this kind. `add` does it
    /// and gives the group's name; it gets no pile if the card isn't owned.
    fn add_to_group(
        &mut self,
        kind: Kind,
        add: impl FnOnce(&UserData, Option<&Slot>) -> Result<String, String> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let State::Loaded(page) = &self.state else {
            return;
        };
        let card_name = page.card.name.clone();
        let any = Slot {
            finish: self.finish(),
            ..Slot::new(page.card.id.clone())
        };
        let pile = match kind {
            Kind::Owned => self.owned_pile(),
            Kind::Wanted => Some(any),
        };
        self.write(window, cx, Revision::collection_changed, move |user| {
            let name = add(user, pile.as_ref())?;
            Ok(match pile {
                Some(_) => format!("Added {card_name} to {name}"),
                // Only a new group can be picked then.
                None => format!("Created {name}, without {card_name}: it isn't in your collection"),
            })
        });
    }

    fn new_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        dialogs::open_new_group(window, cx, move |name, kind, window, cx| {
            let _ = this.update(cx, |this, cx| {
                let create = move |user: &UserData, pile: Option<&Slot>| {
                    let group = match pile {
                        Some(pile) => user.create_group_with(&name, kind, pile, 1)?,
                        None => user.create_group(&name, kind)?,
                    };
                    Ok(group.name)
                };
                this.add_to_group(kind, create, window, cx)
            });
        });
    }

    fn change_group(
        &mut self,
        group: &str,
        pile: &Slot,
        delta: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (group, pile) = (group.to_string(), pile.clone());
        self.write(window, cx, Revision::collection_changed, move |user| {
            user.group_add(&group, &pile, delta)?;
            Ok(String::new())
        });
    }

    fn change_slot(&mut self, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(slot) = self.slot.clone() else {
            return;
        };
        self.deck_write(window, cx, move |user| {
            user.add_to_deck(&slot.deck_id, &slot.slot, delta)?;
            Ok(String::new())
        });
    }

    /// Turn the copies in the context slot into another finish.
    fn change_finish(
        &mut self,
        finish: Finish,
        copies: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.slot.clone() else {
            return;
        };
        if let Some(s) = &mut self.slot {
            s.slot.finish = Some(finish);
        }
        self.deck_write(window, cx, move |user| {
            user.set_finish(&slot.deck_id, &slot.slot, finish, copies)?;
            Ok(String::new())
        });
    }

    /// Switch the context slot to the shown printing.
    fn use_printing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(slot) = self.slot.clone() else {
            return;
        };
        let new_id = self.card_id.clone();
        if let Some(s) = &mut self.slot {
            s.slot.card_id = new_id.clone();
        }
        self.deck_write(window, cx, move |user| {
            user.set_printing(&slot.deck_id, &slot.slot, &new_id)?;
            Ok("Printing changed".to_string())
        });
        cx.notify();
    }

    fn render_user(&self, card: &CardDetail, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.user.as_ref()?;
        let theme = cx.theme();
        let owned = self.owned.as_ref();
        let entries = owned.map(|o| o.entries.as_slice()).unwrap_or_default();
        let total: u32 = entries.iter().map(|e| e.quantity).sum();
        let this_printing = |finish: Finish| -> u32 {
            entries
                .iter()
                .filter(|e| e.card_id == card.id && e.finish == finish)
                .map(|e| e.quantity)
                .sum()
        };
        let (nonfoil, foil) = (this_printing(Finish::Nonfoil), this_printing(Finish::Foil));
        let finish = self.finish();
        let removable = entries.iter().any(|e| {
            e.card_id == card.id && e.finish == finish && e.condition == Condition::NearMint
        });
        let mut printing_parts = Vec::new();
        if nonfoil > 0 {
            printing_parts.push(format!("{nonfoil} nonfoil"));
        }
        if foil > 0 {
            printing_parts.push(format!("{foil} foil"));
        }
        let printing_line = if printing_parts.is_empty() {
            "None of this printing".to_string()
        } else {
            format!("This printing: {}", printing_parts.join(", "))
        };

        let collection = v_flex().gap_2().child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    v_flex()
                        .flex_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("In collection: {total}")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(printing_line),
                        ),
                )
                .child(
                    Checkbox::new("owned-foil")
                        .label("Foil")
                        .checked(self.foil)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.foil = *checked;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("owned-remove")
                        .icon(IconName::Minus)
                        .small()
                        .outline()
                        .disabled(!removable)
                        .tooltip("Remove one near-mint copy of this printing")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.change_owned(-1, window, cx)),
                        ),
                )
                .child(
                    Button::new("owned-add")
                        .icon(IconName::Plus)
                        .small()
                        .outline()
                        .tooltip("Add one near-mint copy of this printing")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.change_owned(1, window, cx)),
                        ),
                ),
        );

        // "Add to deck": pick a board, then a deck.
        let decks = owned.map(|o| o.decks.clone()).unwrap_or_default();
        let this = cx.entity().downgrade();
        let boards = [
            Board::Main,
            Board::Sideboard,
            Board::Maybe,
            Board::Commander,
        ];
        let board_ix = boards
            .iter()
            .position(|b| *b == self.add_board)
            .unwrap_or(0);
        let board_this = this.clone();
        let add = h_flex()
            .gap_2()
            .items_center()
            .child(
                ui::dropdown("add-to-deck")
                    .outline()
                    .icon(IconName::Plus)
                    .label("Add to deck…")
                    .disabled(decks.is_empty())
                    .dropdown_menu(move |mut menu, _, _| {
                        menu = menu.scrollable(true).max_h(px(360.));
                        for deck in &decks {
                            let this = this.clone();
                            let deck = deck.clone();
                            let label = format!(
                                "{}  ·  {}",
                                deck.deck.name,
                                ui::format_name(deck.deck.format.as_deref())
                            );
                            menu = menu.item(PopupMenuItem::new(label).on_click(
                                move |_, window, cx| {
                                    let _ = this
                                        .update(cx, |this, cx| this.add_to_deck(&deck, window, cx));
                                },
                            ));
                        }
                        menu
                    }),
            )
            .child(ui::segmented(
                "add-to-deck-board",
                &["Main", "Side", "Maybe", "Cmdr"],
                board_ix,
                move |i, _, cx| {
                    let _ = board_this.update(cx, |this, cx| {
                        this.add_board = boards[i];
                        cx.notify();
                    });
                },
                cx,
            ));

        let groups = self.render_groups(cx);
        let theme = cx.theme();

        let slot =
            self.slot
                .as_ref()
                .zip(owned.and_then(|o| o.slot.clone()))
                .map(|(DeckSlot { slot, .. }, (deck_name, in_deck))| {
                    let other_printing = slot.card_id != card.id;
                    let quantity = in_deck.as_ref().map_or(0, |c| c.quantity);
                    let mut place = slot.board.display_name().to_string();
                    if let Some(finish) = slot.finish.filter(|f| *f != Finish::Nonfoil) {
                        place = format!("{place} · {}", finish.display_name());
                    }
                    // A click goes to the next finish there is.
                    let finish = in_deck.as_ref().and_then(|c| {
                        let at = c.finishes.iter().position(|f| *f == c.finish)?;
                        let next = *c.finishes.get(at + 1).or(c.finishes.first())?;
                        (next != c.finish).then_some(next)
                    });
                    v_flex()
                        .gap_2()
                        .pt_2()
                        .border_t_1()
                        .border_color(theme.border)
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            Label::new(format!("In {deck_name}: {quantity}"))
                                                .text_sm()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .truncate(),
                                        )
                                        .child(
                                            Label::new(place)
                                                .text_xs()
                                                .text_color(theme.muted_foreground),
                                        ),
                                )
                                .children(finish.map(|finish| {
                                    let name = finish.display_name().to_lowercase();
                                    Button::new("slot-finish")
                                        .small()
                                        .outline()
                                        .label(format!("Make {name}"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.change_finish(finish, quantity, window, cx)
                                        }))
                                }))
                                .child(
                                    Button::new("slot-remove")
                                        .icon(IconName::Minus)
                                        .small()
                                        .outline()
                                        .disabled(quantity == 0)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.change_slot(-1, window, cx)
                                        })),
                                )
                                .child(
                                    Button::new("slot-add")
                                        .icon(IconName::Plus)
                                        .small()
                                        .outline()
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.change_slot(1, window, cx)
                                        })),
                                ),
                        )
                        .when(other_printing && quantity > 0, |s| {
                            s.child(
                                Button::new("use-printing")
                                    .small()
                                    .primary()
                                    .label(format!(
                                        "Use this printing ({} #{}) in the deck",
                                        card.set_code.to_uppercase(),
                                        card.collector_number
                                    ))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.use_printing(window, cx)
                                    })),
                            )
                        })
                        .when(!other_printing && quantity > 0, |s| {
                            s.child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("Pick another printing below to switch the deck to it."),
                            )
                        })
                });

        let owners = (!self.owners.is_empty()).then(|| {
            v_flex()
                .gap_1()
                .pt_2()
                .border_t_1()
                .border_color(theme.border)
                .child(
                    Label::new("Friends who have it")
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .children(self.owners.iter().map(|owner| {
                    let id = &owner.friend_id;
                    h_flex()
                        .gap_2()
                        .child(
                            Label::new(owner.username.clone())
                                .id(ElementId::Name(format!("owner-{id}").into()))
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .truncate(),
                        )
                        .child(
                            Label::new(ui::plural(owner.copies, "copy", "copies"))
                                .id(ElementId::Name(format!("owner-copies-{id}").into()))
                                .text_sm()
                                .text_color(theme.muted_foreground),
                        )
                }))
        });

        Some(
            v_flex()
                .gap_3()
                .p_3()
                .rounded(theme.radius_lg)
                .border_1()
                .border_color(theme.border)
                .bg(theme.secondary.opacity(0.5))
                .child(collection)
                .child(add)
                .child(groups)
                .children(slot)
                .children(owners)
                .into_any_element(),
        )
    }

    /// "Add to group", and the groups the shown printing is in.
    fn render_groups(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let groups = (self.owned.as_ref()).map_or_else(Vec::new, |o| o.groups.clone());
        // The buttons change the printing they're for, so not the previous one's.
        let in_groups = match (&self.owned, &self.state) {
            (Some(owned), State::Loaded(page)) if owned.card_id == page.card.id => {
                owned.in_groups.as_slice()
            }
            _ => &[],
        };
        let owns_it = self.owned_pile().is_some();
        let this = cx.entity().downgrade();
        let add = ui::dropdown("add-to-group")
            .outline()
            .icon(IconName::Plus)
            .label("Add to group…")
            .dropdown_menu(move |menu, _, _| {
                let new_group = {
                    let this = this.clone();
                    move |window: &mut Window, cx: &mut App| {
                        let _ = this.update(cx, |this, cx| this.new_group(window, cx));
                    }
                };
                ui::group_menu(
                    menu,
                    &groups,
                    |g| {
                        let (this, group) = (this.clone(), g.group.clone());
                        PopupMenuItem::new(g.group.name.clone())
                            .disabled(g.group.kind == Kind::Owned && !owns_it)
                            .on_click(move |_, window, cx| {
                                let (id, name) = (group.id.clone(), group.name.clone());
                                let _ = this.update(cx, |this, cx| {
                                    this.add_to_group(
                                        group.kind,
                                        move |user, pile| {
                                            if let Some(pile) = pile {
                                                user.group_add(&id, pile, 1)?;
                                            }
                                            Ok(name)
                                        },
                                        window,
                                        cx,
                                    )
                                });
                            })
                    },
                    new_group,
                )
            });
        let row = |(group, pile, copies): &(GroupSummary, Slot, u32)| {
            let id = &group.group.id;
            let key = format!(
                "{id}-{}-{}-{}",
                pile.finish.as_str(),
                pile.condition.as_str(),
                pile.lang.as_deref().unwrap_or_default()
            );
            let button = |name: &str, icon: IconName, delta: i32| {
                let (id, pile) = (id.clone(), pile.clone());
                ui::icon_button(ElementId::Name(format!("group-{name}-{key}").into()), icon)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.change_group(&id, &pile, delta, window, cx)
                    }))
            };
            // All there are to put in it.
            let full = group.group.kind == Kind::Owned
                && self.owned.as_ref().is_some_and(|owned| {
                    (owned.entries.iter()).any(|e| e.slot() == *pile && e.quantity <= *copies)
                });
            let finish = match pile.finish {
                Finish::Nonfoil => "",
                Finish::Foil => "Foil · ",
                Finish::Etched => "Etched · ",
            };
            let lang = match pile.lang.as_deref() {
                None | Some("en") => String::new(),
                Some(lang) => format!(" · {}", lang.to_uppercase()),
            };
            let what = format!("{finish}{}{lang}", pile.condition.label());
            h_flex()
                .gap_1()
                .items_center()
                .child(
                    Label::new(group.group.name.clone())
                        .id(ElementId::Name(format!("group-name-{key}").into()))
                        .min_w_0()
                        .text_sm()
                        .truncate(),
                )
                .child(
                    Label::new(what)
                        .id(ElementId::Name(format!("group-pile-{key}").into()))
                        .flex_1()
                        .text_xs()
                        .text_color(theme.muted_foreground),
                )
                .child(button("dec", IconName::Minus, -1))
                .child(
                    div()
                        .w(px(28.))
                        .text_center()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(copies.to_string()),
                )
                .child(button("inc", IconName::Plus, 1).disabled(full))
        };
        v_flex()
            .gap_2()
            .items_start()
            .child(add)
            .when(!in_groups.is_empty(), |s| {
                s.child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .children(in_groups.iter().map(row)),
                )
            })
            .into_any_element()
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
            .child(self.render_image(card, image_width, cx))
            .children(self.render_user(card, cx));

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
            .child(self.render_prices(page, cx))
            .child(render_legalities(card, cx))
            .child(section_title(
                format!("Printings ({})", page.printings.len()),
                cx,
            ))
            .into_any_element()
    }

    /// The series the chart shows for `page`: the picked one if this
    /// printing has it, else the marketplace's first, else any.
    fn shown_series<'a>(&self, page: &'a CardPage, cx: &App) -> Option<&'a PriceSeries> {
        let currency = Preferences::current(cx).marketplace.currency();
        self.price_series
            .and_then(|(c, f)| {
                page.prices
                    .iter()
                    .find(|s| s.currency == c && s.finish == f)
            })
            .or_else(|| page.prices.iter().find(|s| s.currency == currency))
            .or_else(|| page.prices.first())
    }

    /// The points of `series` within the picked period, counting back from
    /// its latest day.
    fn period_points<'a>(&self, series: &'a PriceSeries) -> &'a [PricePoint] {
        let points = series.points.as_slice();
        let Some(last) = points.last() else {
            return points;
        };
        // The latest day plus the `days - 1` before it.
        let from = last.day - (self.price_period.days() - 1);
        &points[points.partition_point(|p| p.day < from)..]
    }

    fn hover_chart(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let State::Loaded(page) = &self.state else {
            return;
        };
        let hover = self
            .chart_bounds
            .get()
            .zip(self.shown_series(page, cx))
            .and_then(|(bounds, s)| {
                price_chart::nearest(self.period_points(s), bounds, event.position.x)
            });
        if hover != self.price_hover {
            self.price_hover = hover;
            cx.notify();
        }
    }

    fn render_prices(&self, page: &CardPage, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let Some(series) = self.shown_series(page, cx) else {
            let title = section_title("Price history", cx);
            return v_flex()
                .gap_1()
                .text_sm()
                .child(title)
                .child(
                    div()
                        .text_color(theme.muted_foreground)
                        .child("No price history. Run `mooligan prices` to download it."),
                )
                .into_any_element();
        };
        let (currency, finish) = (series.currency, series.finish);
        let points = self.period_points(series);
        let (Some(first), Some(last)) = (points.first(), points.last()) else {
            return div().into_any_element();
        };

        // Title, with the period picker on the right.
        let this = cx.entity().downgrade();
        let period = self.price_period;
        let title = h_flex()
            .justify_between()
            .items_end()
            .child(section_title("Price history", cx))
            .child(ui::segmented(
                "price-period",
                &PricePeriod::ALL.map(PricePeriod::label),
                PricePeriod::ALL
                    .iter()
                    .position(|p| *p == period)
                    .unwrap_or(0),
                move |i, _, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.price_period = PricePeriod::ALL[i];
                        this.price_hover = None;
                        cx.notify();
                    });
                },
                cx,
            ));

        // Series picker, only when there is a choice.
        let keys: Vec<(Currency, Finish)> =
            page.prices.iter().map(|s| (s.currency, s.finish)).collect();
        let selected = keys
            .iter()
            .position(|k| *k == (currency, finish))
            .unwrap_or(0);
        let labels: Vec<&'static str> = keys.iter().map(|&(c, f)| series_label(c, f)).collect();
        let this = cx.entity().downgrade();
        let picker = (keys.len() > 1).then(|| {
            ui::segmented(
                "price-series",
                &labels,
                selected,
                move |i, _, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.price_series = keys.get(i).copied();
                        this.price_hover = None;
                        cx.notify();
                    });
                },
                cx,
            )
        });

        // Headline: the hovered day, or the latest price and its change.
        let hovered = self.price_hover.and_then(|i| points.get(i));
        let headline = match hovered {
            Some(p) => (money(currency, p.price), None, long_date(p.day)),
            None => {
                let change = last.price - first.price;
                let since = format!("since {}", long_date(first.day));
                (money(currency, last.price), Some(change), since)
            }
        };
        let (price_text, change, caption) = headline;
        let change = change.filter(|_| points.len() > 1).map(|change| {
            let sign = if change < 0. { "−" } else { "+" };
            let pct = if first.price > 0. {
                format!(" ({sign}{:.1}%)", (change / first.price * 100.).abs())
            } else {
                String::new()
            };
            let (arrow, color) = if change > 0.005 {
                ("▲", theme.success)
            } else if change < -0.005 {
                ("▼", theme.danger)
            } else {
                ("■", theme.muted_foreground)
            };
            h_flex()
                .gap_1()
                .text_sm()
                .child(div().text_color(color).child(arrow))
                .child(format!("{sign}{}{pct}", money(currency, change.abs())))
        });
        let (low, high) = points.iter().fold((f64::MAX, f64::MIN), |(lo, hi), p| {
            (lo.min(p.price), hi.max(p.price))
        });

        let chart = PriceChart::new(
            Rc::from(points),
            price_chart::Colors {
                line: theme.chart_1,
                grid: theme.border.opacity(0.6),
                crosshair: theme.muted_foreground.opacity(0.5),
                surface: theme.background,
            },
            self.chart_bounds.clone(),
        )
        .hover(self.price_hover)
        // A new card, series or period replays the draw-in.
        .with_animation(
            ElementId::Name(
                format!(
                    "price-chart-{}-{}-{}-{}",
                    page.card.id,
                    currency.as_str(),
                    finish.as_str(),
                    period.label()
                )
                .into(),
            ),
            // Cubic ease-out: a visible sweep that settles gently.
            Animation::new(CHART_ANIMATION).with_easing(|t| 1. - (1. - t).powi(3)),
            |chart, delta| chart.progress(delta),
        );

        v_flex()
            .gap_2()
            .text_sm()
            .child(title)
            .children(picker)
            .child(
                h_flex()
                    .items_baseline()
                    .gap_2()
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(price_text),
                    )
                    .children(change)
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(caption),
                    ),
            )
            .child(
                div()
                    .id("price-chart")
                    .on_mouse_move(
                        cx.listener(|this, e: &MouseMoveEvent, _, cx| this.hover_chart(e, cx)),
                    )
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        if !*hovered && this.price_hover.is_some() {
                            this.price_hover = None;
                            cx.notify();
                        }
                    }))
                    .child(chart),
            )
            .child(
                h_flex()
                    .justify_between()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(short_date(first.day))
                    .child(format!(
                        "Low {} · High {}",
                        money(currency, low),
                        money(currency, high)
                    ))
                    .child(short_date(last.day)),
            )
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

/// Piles of one printing sort by finish, condition (best first) and language.
fn pile_order(pile: &Slot) -> (Option<usize>, Option<usize>, Option<String>) {
    (
        Finish::ALL.iter().position(|f| *f == pile.finish),
        Condition::ALL.iter().position(|c| *c == pile.condition),
        pile.lang.clone(),
    )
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
                .children(
                    mana_cost
                        .filter(|c| !c.is_empty())
                        .map(|cost| div().pt_1().child(mana::mana_cost(cost, cx))),
                ),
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
                .children(text.lines().map(mana::rules_text))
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
    // The marketplace's prices, then the others.
    let market = Preferences::current(cx).marketplace;
    let prices_on = |market: Marketplace| {
        let money = move |p| ui::money(market.currency(), p);
        let nonfoil = card.prices.on(market, Finish::Nonfoil).map(money);
        let foil = card.prices.on(market, Finish::Foil).map(money);
        nonfoil.into_iter().chain(foil.map(|p| format!("{p} foil")))
    };
    let mine: Vec<String> = prices_on(market).collect();
    let others: Vec<String> = (Marketplace::ALL.into_iter())
        .filter(|m| *m != market)
        .flat_map(prices_on)
        .chain(card.prices.tix.map(|p| ui::money(Currency::Tix, p)))
        .collect();
    let mine = match mine.is_empty() {
        true if others.is_empty() => "No price data".to_string(),
        true => format!("No price on {}", market.name()),
        false => mine.join(" · "),
    };
    // What's only online isn't sold there.
    let shop = (!card.digital).then(|| {
        // They list a card with two sides by its front.
        let name = faces_with_images(card)
            .first()
            .map_or(&card.name, |front| &front.name);
        let url = market.search_url(name);
        h_flex().child(
            Button::new("card-marketplace")
                .outline()
                .small()
                .label(format!("Find on {}", market.name()))
                .icon(IconName::ExternalLink)
                .on_click(move |_, _, cx| cx.open_url(&url)),
        )
    });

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
        .child(Label::new(mine))
        .children((!others.is_empty()).then(|| {
            div()
                .text_color(theme.muted_foreground)
                .child(others.join(" · "))
        }))
        .children(shop.map(|shop| shop.pt_1()))
        .into_any_element()
}

/// How far back the price chart goes, counting back from the latest price.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PricePeriod {
    Days30,
    Days60,
    Days90,
}

impl PricePeriod {
    const ALL: [PricePeriod; 3] = [
        PricePeriod::Days30,
        PricePeriod::Days60,
        PricePeriod::Days90,
    ];

    fn label(self) -> &'static str {
        match self {
            PricePeriod::Days30 => "30D",
            PricePeriod::Days60 => "60D",
            PricePeriod::Days90 => "90D",
        }
    }

    fn days(self) -> i32 {
        match self {
            PricePeriod::Days30 => 30,
            PricePeriod::Days60 => 60,
            PricePeriod::Days90 => 90,
        }
    }
}

fn series_label(currency: Currency, finish: Finish) -> &'static str {
    match (currency, finish) {
        (Currency::Usd, Finish::Nonfoil) => "USD",
        (Currency::Usd, Finish::Foil) => "USD foil",
        (Currency::Usd, Finish::Etched) => "USD etched",
        (Currency::Eur, Finish::Nonfoil) => "EUR",
        (Currency::Eur, Finish::Foil) => "EUR foil",
        (Currency::Eur, Finish::Etched) => "EUR etched",
        (Currency::Tix, Finish::Nonfoil) => "TIX",
        (Currency::Tix, Finish::Foil) => "TIX foil",
        (Currency::Tix, Finish::Etched) => "TIX etched",
    }
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// `Dec 9`
fn short_date(day: i32) -> String {
    let (_, m, d) = mooligan_core::date::civil_from_days(i64::from(day));
    format!("{} {d}", MONTHS[m as usize - 1])
}

/// `Dec 9, 2026`
fn long_date(day: i32) -> String {
    let (y, _, _) = mooligan_core::date::civil_from_days(i64::from(day));
    format!("{}, {y}", short_date(day))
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

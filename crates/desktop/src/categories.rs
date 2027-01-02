//! The menu with a card's categories, those it can be given, and a way to make
//! one ([`scrollrack_core::decks::categories`]): of the cards in the deck
//! editor, and of a card opened from there.

use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::{App, Window, px};
use rusqlite::Connection;
use scrollrack_core::category;
use scrollrack_core::decks::{self, DeckCard, categories};

use crate::dialogs;
use crate::user_data::UserData;

/// The categories to offer for the cards of a deck.
#[derive(Debug, Default)]
pub struct Offered {
    /// Those the deck has, in order.
    pub deck: Vec<String>,
    /// Others: see [`categories::suggestions`].
    pub suggested: Vec<String>,
}

impl Offered {
    /// Those for the deck that has `cards`.
    pub fn load(
        conn: &Connection,
        deck_id: &str,
        cards: &[DeckCard],
    ) -> Result<Offered, decks::Error> {
        Ok(Offered {
            deck: categories::of_deck(cards),
            suggested: categories::suggestions(conn, deck_id)?,
        })
    }
}

/// What was picked in the [`menu`].
pub enum Change {
    Give(Vec<String>),
    Take(String),
}

impl Change {
    /// Do it to a card of a deck.
    pub fn save(self, user: &UserData, deck: &str, oracle_id: &str) -> Result<(), String> {
        match self {
            Change::Give(names) => user.add_categories(deck, oracle_id, &names),
            Change::Take(name) => user.remove_category(deck, oracle_id, &name),
        }
    }
}

/// Add the categories to a menu, with those the card `has` checked: picking one
/// gives it to the card, or takes it back.
pub fn menu(
    menu: PopupMenu,
    has: &[String],
    offered: &Offered,
    change: impl Fn(Change, &mut Window, &mut App) + Clone + 'static,
) -> PopupMenu {
    let item = |name: &String, checked: bool| {
        let (name, change) = (name.clone(), change.clone());
        PopupMenuItem::new(name.clone())
            .checked(checked)
            .on_click(move |_, window, cx| {
                let picked = match checked {
                    true => Change::Take(name.clone()),
                    false => Change::Give(vec![name.clone()]),
                };
                change(picked, window, cx)
            })
    };
    let mut menu = menu.scrollable(true).max_h(px(360.));
    for name in &offered.deck {
        let key = category::key(name);
        let checked = has.iter().any(|has| category::key(has) == key);
        menu = menu.item(item(name, checked));
    }
    if !offered.deck.is_empty() {
        menu = menu.separator();
    }
    if !offered.suggested.is_empty() {
        menu = menu.label("Suggestions");
        for name in &offered.suggested {
            menu = menu.item(item(name, false));
        }
        menu = menu.separator();
    }
    let change = change.clone();
    menu.item(
        PopupMenuItem::new("New category…").on_click(move |_, window, cx| {
            let change = change.clone();
            dialogs::open_name_dialog(
                "New category",
                "Add",
                "",
                None,
                window,
                cx,
                move |text, _, window, cx| {
                    let mut names = category::names(&text);
                    if names.is_empty() {
                        // For the error that says so.
                        names.push(text);
                    }
                    change(Change::Give(names), window, cx)
                },
            )
        }),
    )
}

//! Shared domain logic for Scroll Rack: card catalog, search, decks,
//! collection, sync and friends. UIs (GPUI desktop, SwiftUI/Compose via
//! UniFFI) sit on top.
//!
//! Two SQLite files: the card catalog (rebuilt from Scryfall, see
//! [`catalog`]) and the user's data (decks, collection; see
//! [`db::open_user`]), which attaches the catalog read-only.

pub mod art;
pub mod backup;
pub mod bracket;
pub mod buildable;
pub mod cards;
pub mod catalog;
pub mod category;
pub mod collection;
pub mod combos;
pub mod date;
pub mod db;
pub mod deck_sites;
pub mod decklist;
pub mod decks;
pub mod dirs;
pub mod drops;
pub mod env;
pub mod friends;
pub mod groups;
pub mod ids;
pub mod legality;
pub mod mana;
pub mod model;
pub mod news;
pub mod prices;
pub mod refresh;
pub mod search;
pub mod sets;
pub mod settings;
pub mod sync;

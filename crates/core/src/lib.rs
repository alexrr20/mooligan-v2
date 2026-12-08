//! Shared domain logic for Mooligan: card catalog, search, and (later) decks,
//! collections and sync. UIs (GPUI desktop, SwiftUI/Compose via UniFFI) sit on top.

pub mod cards;
pub mod catalog;
pub mod db;
pub mod mana;
pub mod model;
pub mod search;

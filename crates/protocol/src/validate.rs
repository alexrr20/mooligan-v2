//! The rules a change must meet. The server rejects a whole batch over one
//! bad change, so the client checks with the same code and leaves such a
//! change out rather than block everything behind it.

use crate::{
    BOARDS, Batch, CONDITIONS, CollectionChange, DeckCardChange, DeckChange, FINISHES,
    MAX_BATCH_CHANGES, MAX_DECK_DESCRIPTION, MAX_DECK_NAME, MAX_QUANTITY, MAX_USERNAME,
    MIN_USERNAME,
};
use std::collections::HashSet;

impl Batch {
    /// Why the server must reject this batch, if it must.
    pub fn check(&self) -> Result<(), &'static str> {
        let c = &self.changes;
        if !is_uuid(&self.id) {
            return Err("bad batch id");
        }
        if c.len() > MAX_BATCH_CHANGES {
            return Err("too many changes");
        }
        if !c.decks.iter().all(DeckChange::is_valid) {
            return Err("bad deck");
        }
        if !c.deck_cards.iter().all(DeckCardChange::is_valid) {
            return Err("bad deck card");
        }
        if !c.collection.iter().all(CollectionChange::is_valid) {
            return Err("bad collection entry");
        }
        let decks: HashSet<_> = c.decks.iter().map(|d| &d.id).collect();
        let deck_cards: HashSet<_> = c
            .deck_cards
            .iter()
            .map(|d| (&d.deck_id, &d.board, &d.card_id))
            .collect();
        let collection: HashSet<_> = c
            .collection
            .iter()
            .map(|e| (&e.card_id, &e.finish, &e.condition, &e.lang))
            .collect();
        if decks.len() + deck_cards.len() + collection.len() != c.len() {
            return Err("the same row twice");
        }
        Ok(())
    }
}

impl DeckChange {
    pub fn is_valid(&self) -> bool {
        is_uuid(&self.id)
            && self
                .name
                .as_deref()
                .is_none_or(|s| is_text(s, MAX_DECK_NAME))
            && self
                .description
                .as_deref()
                .is_none_or(|s| is_text(s, MAX_DECK_DESCRIPTION))
            && self
                .format
                .as_ref()
                .and_then(|f| f.as_deref())
                .is_none_or(is_key)
    }
}

impl DeckCardChange {
    pub fn is_valid(&self) -> bool {
        is_uuid(&self.deck_id)
            && is_uuid(&self.card_id)
            && is_uuid(&self.oracle_id)
            && BOARDS.contains(&self.board.as_str())
            && (0..=MAX_QUANTITY).contains(&self.quantity)
    }
}

impl CollectionChange {
    pub fn is_valid(&self) -> bool {
        is_uuid(&self.card_id)
            && is_uuid(&self.oracle_id)
            && FINISHES.contains(&self.finish.as_str())
            && CONDITIONS.contains(&self.condition.as_str())
            && is_key(&self.lang)
            && self.delta != 0
            && (-MAX_QUANTITY..=MAX_QUANTITY).contains(&self.delta)
    }
}

/// The lowercase hyphenated form only, so an id has one spelling.
pub fn is_uuid(s: &str) -> bool {
    s.len() == 36 && !s.bytes().any(|b| b.is_ascii_uppercase()) && uuid::Uuid::try_parse(s).is_ok()
}

/// A format or language key. Any plausible one, so a client with a newer
/// list still syncs.
fn is_key(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// The one spelling a username is stored and compared with, or `None` if
/// `s` can't be one: trimmed and lowercased, then [`MIN_USERNAME`] to
/// [`MAX_USERNAME`] of `a-z`, `0-9` and `_`, starting with a letter.
pub fn normalize_username(s: &str) -> Option<String> {
    let name = s.trim().to_ascii_lowercase();
    let ok = (MIN_USERNAME..=MAX_USERNAME).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    ok.then_some(name)
}

/// At most `max` characters, and none that Postgres can't store.
fn is_text(s: &str, max: usize) -> bool {
    !s.contains('\0') && s.chars().count() <= max
}

/// `s` made to fit [`DeckChange::is_valid`]'s rule for text.
pub fn clip(s: &str, max: usize) -> String {
    s.chars().filter(|c| *c != '\0').take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Changes;

    const ID: &str = "01890a5d-ac96-774b-bcce-b302099a8057";

    fn entry() -> CollectionChange {
        CollectionChange {
            card_id: ID.into(),
            finish: "foil".into(),
            condition: "nm".into(),
            lang: "en".into(),
            oracle_id: ID.into(),
            delta: 1,
        }
    }

    #[test]
    fn uuids_have_one_spelling() {
        assert!(is_uuid(ID));
        assert!(!is_uuid(&ID.to_uppercase()));
        assert!(!is_uuid(&ID.replace('-', "")));
        assert!(!is_uuid(""));
    }

    #[test]
    fn bad_entries_and_repeats_are_rejected() {
        assert!(entry().is_valid());
        for bad in [
            CollectionChange {
                delta: 0,
                ..entry()
            },
            CollectionChange {
                delta: MAX_QUANTITY + 1,
                ..entry()
            },
            CollectionChange {
                finish: "shiny".into(),
                ..entry()
            },
            CollectionChange {
                lang: "en'".into(),
                ..entry()
            },
            CollectionChange {
                card_id: "x".into(),
                ..entry()
            },
        ] {
            assert!(!bad.is_valid(), "{bad:?}");
        }
        let batch = |collection| Batch {
            id: ID.into(),
            changes: Changes {
                collection,
                ..Default::default()
            },
        };
        assert!(batch(vec![entry()]).check().is_ok());
        assert!(batch(vec![entry(), entry()]).check().is_err());
    }

    #[test]
    fn usernames_have_one_spelling() {
        assert_eq!(normalize_username(" Ann_99 ").as_deref(), Some("ann_99"));
        assert_eq!(normalize_username("abc").as_deref(), Some("abc"));
        assert!(normalize_username(&"a".repeat(MAX_USERNAME)).is_some());
        for bad in [
            "",
            "ab",
            "9lives",
            "_ann",
            "ann-o",
            "ann o",
            "ann.o",
            "anné",
            "ann\0",
            &"a".repeat(MAX_USERNAME + 1),
        ] {
            assert_eq!(normalize_username(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn clipped_text_is_valid() {
        let s = clip("a\0é🂡b", 3);
        assert_eq!(s, "aé🂡");
        assert!(is_text(&s, 3));
    }
}

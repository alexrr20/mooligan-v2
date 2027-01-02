//! The rules a change must meet. The server rejects a whole batch over one
//! bad change, so the client checks with the same code and leaves such a
//! change out rather than block everything behind it.

use crate::{
    BOARDS, BRACKETS, Batch, CONDITIONS, CollectionChange, DeckCardChange, DeckCategoriesChange,
    DeckChange, FINISHES, GROUP_KINDS, GroupCardChange, GroupChange, MAX_BANNER_POSITION,
    MAX_BATCH_CHANGES, MAX_CARD_CATEGORIES, MAX_CATEGORY_NAME, MAX_COMMENT, MAX_DECK_DESCRIPTION,
    MAX_DECK_NAME, MAX_GROUP_NAME, MAX_QUANTITY, MAX_USERNAME, MIN_USERNAME,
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
        if !(c.deck_categories.iter()).all(DeckCategoriesChange::is_valid) {
            return Err("bad categories");
        }
        if !c.collection.iter().all(CollectionChange::is_valid) {
            return Err("bad collection entry");
        }
        if !c.groups.iter().all(GroupChange::is_valid) {
            return Err("bad group");
        }
        if !c.group_cards.iter().all(GroupCardChange::is_valid) {
            return Err("bad group card");
        }
        let decks: HashSet<_> = c.decks.iter().map(|d| &d.id).collect();
        let deck_cards: HashSet<_> = c
            .deck_cards
            .iter()
            .map(|d| (&d.deck_id, &d.board, &d.card_id, &d.finish))
            .collect();
        let deck_categories: HashSet<_> = c
            .deck_categories
            .iter()
            .map(|d| (&d.deck_id, &d.oracle_id))
            .collect();
        let collection: HashSet<_> = c
            .collection
            .iter()
            .map(|e| (&e.card_id, &e.finish, &e.condition, &e.lang))
            .collect();
        let groups: HashSet<_> = c.groups.iter().map(|g| &g.id).collect();
        let group_cards: HashSet<_> = c
            .group_cards
            .iter()
            .map(|e| (&e.group_id, &e.card_id, &e.finish, &e.condition, &e.lang))
            .collect();
        let rows = decks.len()
            + deck_cards.len()
            + deck_categories.len()
            + collection.len()
            + groups.len()
            + group_cards.len();
        if rows != c.len() {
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
            && self
                .banner_card_id
                .as_ref()
                .and_then(|id| id.as_deref())
                .is_none_or(is_uuid)
            && self
                .banner_position
                .flatten()
                .is_none_or(|p| (0..=MAX_BANNER_POSITION).contains(&p))
            && self.bracket.flatten().is_none_or(|b| BRACKETS.contains(&b))
    }
}

impl DeckCardChange {
    pub fn is_valid(&self) -> bool {
        is_uuid(&self.deck_id)
            && is_uuid(&self.card_id)
            && is_uuid(&self.oracle_id)
            && BOARDS.contains(&self.board.as_str())
            && FINISHES.contains(&self.finish.as_str())
            && (0..=MAX_QUANTITY).contains(&self.quantity)
    }
}

impl DeckCategoriesChange {
    pub fn is_valid(&self) -> bool {
        let names: HashSet<_> = self.categories.iter().collect();
        is_uuid(&self.deck_id)
            && is_uuid(&self.oracle_id)
            && self.categories.len() <= MAX_CARD_CATEGORIES
            && names.len() == self.categories.len()
            && self.categories.iter().all(|name| is_category(name))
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

impl GroupChange {
    pub fn is_valid(&self) -> bool {
        is_uuid(&self.id)
            && GROUP_KINDS.contains(&self.kind.as_str())
            && self
                .name
                .as_deref()
                .is_none_or(|s| is_text(s, MAX_GROUP_NAME))
    }
}

impl GroupCardChange {
    pub fn is_valid(&self) -> bool {
        is_uuid(&self.group_id)
            && is_uuid(&self.card_id)
            && is_uuid(&self.oracle_id)
            && FINISHES.contains(&self.finish.as_str())
            && CONDITIONS.contains(&self.condition.as_str())
            && is_key(&self.lang)
            && (0..=MAX_QUANTITY).contains(&self.quantity)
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

/// A comment as it's stored, or `None` if there's nothing to say or it's
/// longer than [`MAX_COMMENT`]: trimmed, without control characters but line
/// breaks, and at most one empty line in a row.
pub fn comment_text(s: &str) -> Option<String> {
    let mut text = String::new();
    let mut breaks = 0;
    for line in s.lines() {
        let line: String = line.chars().filter(|c| !c.is_control()).collect();
        let line = line.trim_end();
        if !line.is_empty() {
            if !text.is_empty() {
                text.push_str(&"\n".repeat(breaks.min(2)));
            }
            text.push_str(line);
            breaks = 0;
        }
        breaks += 1;
    }
    let text = text.trim();
    (!text.is_empty() && text.chars().count() <= MAX_COMMENT).then(|| text.to_string())
}

/// At most `max` characters, and none that Postgres can't store.
fn is_text(s: &str, max: usize) -> bool {
    !s.contains('\0') && s.chars().count() <= max
}

/// What a category may be called. The app is stricter, to keep them readable in
/// the deck lists of other sites.
pub fn is_category(s: &str) -> bool {
    !s.trim().is_empty() && !s.contains(char::is_control) && is_text(s, MAX_CATEGORY_NAME)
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
    fn there_are_five_brackets() {
        let deck = |bracket| DeckChange {
            id: ID.into(),
            name: None,
            format: None,
            description: None,
            banner_card_id: None,
            banner_position: None,
            bracket,
            public: None,
            deleted: false,
            created_at: 0,
        };
        for good in [None, Some(None), Some(Some(1)), Some(Some(5))] {
            assert!(deck(good).is_valid(), "{good:?}");
        }
        for bad in [-1, 0, 6] {
            assert!(!deck(Some(Some(bad))).is_valid(), "{bad}");
        }
    }

    #[test]
    fn bad_groups_and_repeats_are_rejected() {
        let group = GroupChange {
            id: ID.into(),
            name: Some("Trade binder".into()),
            kind: "owned".into(),
            deleted: false,
            created_at: 0,
        };
        let card = GroupCardChange {
            group_id: ID.into(),
            card_id: ID.into(),
            finish: "foil".into(),
            condition: "nm".into(),
            lang: "en".into(),
            oracle_id: ID.into(),
            quantity: 0,
        };
        let check = |groups: &[&GroupChange], group_cards: &[&GroupCardChange]| {
            Batch {
                id: ID.into(),
                changes: Changes {
                    groups: groups.iter().map(|g| (*g).clone()).collect(),
                    group_cards: group_cards.iter().map(|c| (*c).clone()).collect(),
                    ..Default::default()
                },
            }
            .check()
        };
        assert_eq!(check(&[&group], &[&card]), Ok(()));
        assert!(check(&[&group, &group], &[]).is_err());
        assert!(check(&[], &[&card, &card]).is_err());
        let borrowed = GroupChange {
            kind: "borrowed".into(),
            ..group.clone()
        };
        let long = GroupChange {
            name: Some("x".repeat(MAX_GROUP_NAME + 1)),
            ..group.clone()
        };
        assert!(check(&[&borrowed], &[]).is_err());
        assert!(check(&[&long], &[]).is_err());
        let negative = GroupCardChange {
            quantity: -1,
            ..card.clone()
        };
        assert!(check(&[], &[&negative]).is_err());
    }

    #[test]
    fn bad_categories_and_repeats_are_rejected() {
        let change = |names: &[&str]| DeckCategoriesChange {
            deck_id: ID.into(),
            oracle_id: ID.into(),
            categories: names.iter().map(|n| n.to_string()).collect(),
        };
        let check = |changes: &[DeckCategoriesChange]| {
            Batch {
                id: ID.into(),
                changes: Changes {
                    deck_categories: changes.to_vec(),
                    ..Default::default()
                },
            }
            .check()
        };
        for good in [&[][..], &["Ramp"], &["Ramp", "Card draw", "ramp"]] {
            assert_eq!(check(&[change(good)]), Ok(()), "{good:?}");
        }
        let long = "é".repeat(MAX_CATEGORY_NAME + 1);
        for bad in [
            &["Ramp", "Ramp"][..],
            &[""],
            &[" "],
            &["a\0"],
            &["a\nb"],
            &[&long],
        ] {
            assert!(check(&[change(bad)]).is_err(), "{bad:?}");
        }
        let many: Vec<String> = (0..=MAX_CARD_CATEGORIES).map(|i| i.to_string()).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(check(&[change(&many)]).is_err());
        assert!(check(&[change(&many[1..])]).is_ok());
        assert!(check(&[change(&["Ramp"]), change(&[])]).is_err());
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
    fn comments_are_tidied() {
        let tidy = |s: &str| comment_text(s);
        assert_eq!(tidy("  Nice deck! \r\n").as_deref(), Some("Nice deck!"));
        assert_eq!(
            tidy("One\nTwo\n\n\n\n\tThree\u{1b}[31m\0").as_deref(),
            Some("One\nTwo\n\nThree[31m")
        );
        assert_eq!(tidy(" \n\t\n\0"), None);
        assert!(tidy(&"é".repeat(MAX_COMMENT)).is_some());
        assert_eq!(tidy(&"é".repeat(MAX_COMMENT + 1)), None);
    }

    #[test]
    fn clipped_text_is_valid() {
        let s = clip("a\0é🂡b", 3);
        assert_eq!(s, "aé🂡");
        assert!(is_text(&s, 3));
    }
}

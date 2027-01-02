//! Names of categories: what a card is in a deck for, in the user's own words
//! ("Ramp", "Removal"). [`crate::decks::categories`] keeps them.

use scrollrack_protocol::{MAX_CARD_CATEGORIES, MAX_CATEGORY_NAME};

/// What sets names apart, or says something else, in the card lists of deck
/// sites ([`crate::decklist`]). No name has any of them, so that a list with
/// categories is read as it was written.
const SEPARATORS: [char; 8] = [',', ';', '#', '[', ']', '{', '}', '^'];

/// What to suggest to someone without categories of their own.
pub const USUAL: [&str; 6] = [
    "Ramp",
    "Card draw",
    "Removal",
    "Board wipes",
    "Protection",
    "Win conditions",
];

/// `text` as the name of a category: without the characters no name has, a
/// single space between words, and at most [`MAX_CATEGORY_NAME`] characters.
/// `None` if that leaves nothing.
pub fn name(text: &str) -> Option<String> {
    let apart = |c: char| c.is_whitespace() || c.is_control() || SEPARATORS.contains(&c);
    let words: Vec<&str> = text.split(apart).filter(|w| !w.is_empty()).collect();
    let name: String = words.join(" ").chars().take(MAX_CATEGORY_NAME).collect();
    let name = name.trim_end();
    (!name.is_empty()).then(|| name.to_string())
}

/// The names in a list of them such as "Ramp, Card draw".
pub fn names(text: &str) -> Vec<String> {
    text.split([',', ';', '#']).filter_map(name).collect()
}

/// What names are compared by: "ramp" and "Ramp" are the same category.
pub fn key(name: &str) -> String {
    name.to_lowercase()
}

/// A card's names the way they're kept: as [`tidy_all`] has them, and no more
/// than a card may have.
pub fn tidy(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut names = tidy_all(names);
    names.truncate(MAX_CARD_CATEGORIES);
    names
}

/// Names in order, each once. The first spelling stays.
pub fn tidy_all(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut names: Vec<(String, String)> = names.into_iter().map(|n| (key(&n), n)).collect();
    // Stable: the same ones stay in the order they came in.
    names.sort_by(|(a, _), (b, _)| a.cmp(b));
    names.dedup_by(|(a, _), (b, _)| a == b);
    names.into_iter().map(|(_, name)| name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use scrollrack_protocol::validate::is_category;

    #[test]
    fn names_are_tidied() {
        for (text, tidied) in [
            ("Ramp", Some("Ramp")),
            ("  Card \t draw\n", Some("Card draw")),
            ("[Ramp, early] #1", Some("Ramp early 1")),
            ("Ritual/Treasure!", Some("Ritual/Treasure!")),
            ("a\0b", Some("a b")),
            (" ,#{} ", None),
            ("", None),
        ] {
            assert_eq!(name(text).as_deref(), tidied, "{text:?}");
        }
        let long = name(&"é ".repeat(MAX_CATEGORY_NAME)).unwrap();
        assert!(long.chars().count() < MAX_CATEGORY_NAME, "{long:?}");
        assert!(is_category(&long) && !long.ends_with(' '));
    }

    #[test]
    fn a_list_of_names_is_split() {
        assert_eq!(names("Ramp, Card draw;,#Win"), ["Ramp", "Card draw", "Win"]);
        assert!(names(" , ").is_empty());
    }

    #[test]
    fn repeats_go_whatever_their_case() {
        let list = |names: &[&str]| tidy(names.iter().map(|n| n.to_string()));
        assert_eq!(
            list(&["ramp", "Draw", "RAMP", "É", "é"]),
            ["Draw", "ramp", "É"]
        );
        let many: Vec<String> = (0..50).map(|i| format!("{i:02}")).collect();
        assert_eq!(tidy_all(many.clone()).len(), 50);
        assert_eq!(tidy(many).len(), MAX_CARD_CATEGORIES);
    }

    #[test]
    fn what_is_suggested_could_be_typed() {
        for usual in USUAL {
            assert_eq!(name(usual).as_deref(), Some(usual));
        }
    }
}

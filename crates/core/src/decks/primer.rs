//! Card names in a deck's primer ([`super::Deck::description`]), which is
//! Markdown with cards written `[[Name]]`, as deck sites do.

use std::ops::Range;

use rusqlite::Connection;

use super::DeckCard;
use crate::decklist;
use crate::model::text;

/// A primer to show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Primer {
    /// With links for the cards: see [`Primer::card`].
    pub markdown: String,
    /// The cards named, in order.
    names: Vec<String>,
}

const CARD_LINK: &str = "card:";

impl Primer {
    pub fn new(description: &str) -> Primer {
        let mut primer = Primer::default();
        let mut rest = 0;
        for range in card_names(description) {
            let name = &description[range.clone()];
            primer
                .markdown
                .push_str(&description[rest..range.start - 2]);
            primer.markdown.push('[');
            for c in name.trim().chars() {
                if c.is_ascii_punctuation() {
                    primer.markdown.push('\\');
                }
                primer.markdown.push(c);
            }
            let ix = primer.names.len();
            primer.markdown.push_str(&format!("]({CARD_LINK}{ix})"));
            primer.names.push(name.trim().to_string());
            rest = range.end + 2;
        }
        primer.markdown.push_str(&description[rest..]);
        primer
    }

    /// The name of the card a link is for, if it's for one.
    pub fn card(&self, link: &str) -> Option<&str> {
        let ix: usize = link.strip_prefix(CARD_LINK)?.parse().ok()?;
        self.names.get(ix).map(String::as_str)
    }
}

/// Where the names are between `[[` and `]]`, on one line and outside code.
fn card_names(description: &str) -> Vec<Range<usize>> {
    let mut names = Vec::new();
    let mut fenced = false;
    let mut start = 0;
    for line in description.split_inclusive('\n') {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        } else if !fenced {
            let mut at = 0;
            let mut code = false;
            while let Some(c) = line[at..].chars().next() {
                if c == '`' {
                    code = !code;
                } else if !code
                    && let Some(rest) = line[at..].strip_prefix("[[")
                    && let Some(len) = rest.find("]]")
                    && !rest[..len].trim().is_empty()
                    && !rest[..len].contains(['[', '`'])
                {
                    let from = at + 2;
                    names.push(start + from..start + from + len);
                    at = from + len + 2;
                    continue;
                }
                at += c.len_utf8();
            }
        }
        start += line.len();
    }
    names
}

/// The printing to show for a card named in the primer: the deck's, or else
/// the card's default one. A set and number after the name are understood, as
/// in deck lists. `None` if there's no such card.
pub fn find_card(
    conn: &Connection,
    cards: &[DeckCard],
    name: &str,
) -> rusqlite::Result<Option<String>> {
    let folded = text::fold(name);
    let in_deck = cards.iter().find(|c| {
        (c.card.as_ref()).is_some_and(|c| {
            text::fold(&c.name) == folded || c.name.split(" // ").any(|n| text::fold(n) == folded)
        })
    });
    if let Some(card) = in_deck {
        // Another one's, if the deck's has left the catalog.
        return Ok(card.card.as_ref().map(|c| c.id.clone()));
    }
    // With a quantity, so names that start with a number stay names.
    let list = decklist::parse(&format!("1 {name}"));
    let found = decklist::resolve(conn, &list)?.entries;
    Ok(found.into_iter().next().map(|e| e.card_id))
}

#[cfg(test)]
mod tests {
    use super::super::tests::catalog;
    use super::super::{Slot, add_card, create_deck, deck};
    use super::*;
    use crate::model::Board;

    #[test]
    fn card_names_become_links() {
        let primer = Primer::new("# Plan\nCast [[Goblin Guide]], then [[ Fire // Ice ]].\n");
        assert_eq!(
            primer.markdown,
            "# Plan\nCast [Goblin Guide](card:0), then [Fire \\/\\/ Ice](card:1).\n"
        );
        assert_eq!(primer.card("card:0"), Some("Goblin Guide"));
        assert_eq!(primer.card("card:1"), Some("Fire // Ice"));
        assert_eq!(primer.card("card:2"), None);
        assert_eq!(primer.card("https://example.com"), None);
    }

    #[test]
    fn other_brackets_stay() {
        for text in [
            "",
            "[a link](https://example.com)",
            "[[never closed",
            "[[]] and [[  ]]",
            "[[over two\nlines]]",
            "`[[code]]`",
            "```\n[[code]]\n```\n",
            "é[[é",
        ] {
            assert_eq!(Primer::new(text).markdown, text);
        }
        assert_eq!(Primer::new("`a` [[b]]").names, ["b"]);
        assert_eq!(Primer::new("[[[b]]").names, ["b"]);
    }

    #[test]
    fn the_decks_printing_comes_first() {
        let conn = catalog();
        let d = create_deck(&conn, "Burn", None).unwrap();
        let find = |name: &str| {
            let cards = deck(&conn, &d.id).unwrap().unwrap().cards;
            find_card(&conn, &cards, name).unwrap()
        };
        let default = find("Lightning Bolt").unwrap();
        let other = ["bolt-m10", "bolt-2xm"]
            .into_iter()
            .find(|id| *id != default)
            .unwrap();
        add_card(&conn, &d.id, &Slot::new(Board::Main, other), 1).unwrap();
        assert_eq!(find("lightning bolt").as_deref(), Some(other));
        assert_eq!(find("Goblin Guide").as_deref(), Some("guide"));
        assert_eq!(find("No Such Card"), None);
        assert_eq!(find("Deck"), None);

        // A printing that left the catalog can't be shown.
        conn.execute("DELETE FROM cards WHERE id = ?1", [other])
            .unwrap();
        assert_eq!(find("Lightning Bolt"), Some(default));
    }
}

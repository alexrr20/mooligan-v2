//! What's likely to be in a deck, to tell without reading it how much of it is
//! in the pool.
//!
//! Decks were compared with a real collection to get here. What tells most is
//! whether a deck's theme is one the collection has cards for, then its
//! colors. How many people look at it says nothing about it.

use std::collections::{BTreeSet, HashMap, HashSet};

use rusqlite::Connection;

use super::{Error, FORMAT, Pool, popularity};
use crate::deck_sites::Listing;
use crate::model::{color, format};

/// What a card counts for when a deck is about one of its types: a deck of
/// Elves is mostly Elves.
const THEME: f64 = 8.;
/// The rank of cards that have none.
const UNRANKED: f64 = 30_000.;
/// Ranks of the cards worth looking for decks with. Those before are in every
/// kind of deck, and those after in few that anyone looks at.
const TELLING: std::ops::Range<f64> = 300. ..8_000.;
/// What the others count for.
const NOT_TELLING: f64 = 0.3;
/// What a card counts for next to one that was looked for and shares a type
/// with it, or only its colors: it would find many of the same decks. A few
/// of each is good, as a deck that comes up again has more of the cards.
const SAME_TYPE: f64 = 0.8;
const SAME_COLORS: f64 = 0.9;

struct Candidate {
    oracle_id: String,
    name: String,
    identity: u8,
    /// How likely it's in any deck that can have it.
    weight: f64,
    owned: bool,
    /// Subtypes, as numbers.
    types: Vec<usize>,
    creature: bool,
    /// Only of those in the pool.
    text: String,
    rank: f64,
}

/// The cards of the format, and which are in the pool. The weights are summed,
/// so that thousands of cards and decks can be compared without going through
/// all of them for each.
pub(super) struct Odds {
    cards: Vec<Candidate>,
    /// Numbers of the subtypes.
    types: HashMap<String, usize>,
    /// Of the cards with exactly this color identity: those in the pool, and
    /// all.
    by_identity: [(f64, f64); 32],
    by_type: HashMap<usize, Vec<usize>>,
}

/// A card to look for decks with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Pick {
    pub oracle_id: String,
    pub name: String,
}

impl Odds {
    pub fn new(conn: &Connection, pool: &Pool) -> Result<Odds, Error> {
        let mut types = HashMap::new();
        let cards = candidates(conn, pool, &mut types)?;
        let mut odds = Odds {
            by_identity: [(0., 0.); 32],
            by_type: HashMap::new(),
            cards: Vec::new(),
            types,
        };
        for (i, card) in cards.iter().enumerate() {
            let sum = &mut odds.by_identity[usize::from(card.identity & color::ALL)];
            add(sum, card, 1.);
            for t in &card.types {
                odds.by_type.entry(*t).or_default().push(i);
            }
        }
        odds.cards = cards;
        Ok(odds)
    }

    /// The part of the cards that's in the pool, of those that go in a deck of
    /// these colors and types, each by how likely the deck has it. Only good
    /// for comparing.
    fn share(&self, identity: u8, theme: &BTreeSet<usize>, without: Option<&Candidate>) -> f64 {
        let fits = |card: u8| card & !identity == 0;
        let mut sum = (0., 0.);
        for (identity, (owned, all)) in (0u8..).zip(self.by_identity) {
            if fits(identity) {
                sum = (sum.0 + owned, sum.1 + all);
            }
        }
        for t in theme {
            for card in self.by_type.get(t).into_iter().flatten() {
                let card = &self.cards[*card];
                // Once, however many of the types it has.
                let first = card.types.iter().find(|t| theme.contains(t));
                if fits(card.identity) && first == Some(t) {
                    add(&mut sum, card, THEME - 1.);
                }
            }
        }
        if let Some(card) = without {
            let themed = card.types.iter().any(|t| theme.contains(t));
            add(&mut sum, card, if themed { -THEME } else { -1. });
        }
        // What's left after taking one out may be only the rounding.
        if sum.1 > 1e-9 {
            (sum.0 / sum.1).max(0.)
        } else {
            0.
        }
    }

    /// The types a deck around the card has.
    fn around(&self, card: &Candidate) -> BTreeSet<usize> {
        let mut types = theme(&card.text, &self.types);
        if card.creature {
            // Humans are in every deck, and few are about them.
            let human = self.types.get("Human");
            types.extend(card.types.iter().filter(|t| Some(*t) != human));
        }
        types
    }

    /// How much of the decks around the card is in the pool.
    fn affinity(&self, card: &Candidate, around: &BTreeSet<usize>) -> f64 {
        let identity = match card.identity {
            // They go in any.
            0 => color::ALL,
            identity => identity,
        };
        self.share(identity, around, Some(card))
    }

    /// Up to `n` cards of the pool to look for decks with, the ones whose
    /// decks are likely to have the most of the pool first. Not `lately`, those
    /// that were looked for already, by Oracle id.
    pub fn picks(&self, lately: &HashSet<String>, n: usize) -> Vec<Pick> {
        struct Choice<'a> {
            card: &'a Candidate,
            around: BTreeSet<usize>,
            value: f64,
        }
        fn next_to(others: &mut [Choice], (identity, around): (u8, &BTreeSet<usize>)) {
            for other in others {
                if !other.around.is_disjoint(around) {
                    other.value *= SAME_TYPE;
                } else if other.card.identity == identity {
                    other.value *= SAME_COLORS;
                }
            }
        }
        let mut choices = Vec::new();
        let mut before = Vec::new();
        for card in self.cards.iter().filter(|c| c.owned) {
            let around = self.around(card);
            if lately.contains(&card.oracle_id) {
                before.push((card.identity, around));
                continue;
            }
            let telling = match TELLING.contains(&card.rank) {
                true => 1.,
                false => NOT_TELLING,
            };
            choices.push(Choice {
                value: self.affinity(card, &around) * telling,
                card,
                around,
            });
        }
        for (identity, around) in &before {
            next_to(&mut choices, (*identity, around));
        }
        let mut picks = Vec::new();
        while picks.len() < n {
            let best = (0..choices.len()).max_by(|a, b| {
                let (a, b) = (&choices[*a], &choices[*b]);
                (a.value.total_cmp(&b.value))
                    .then(b.card.rank.total_cmp(&a.card.rank))
                    .then(b.card.name.cmp(&a.card.name))
            });
            let Some(best) = best else { break };
            let best = choices.swap_remove(best);
            next_to(&mut choices, (best.card.identity, &best.around));
            picks.push(Pick {
                oracle_id: best.card.oracle_id.clone(),
                name: best.card.name.clone(),
            });
        }
        picks
    }

    /// How good a deck is likely to be, from what the site says of it in a
    /// list. It came up for `hits` cards of the pool. Only good for comparing.
    ///
    /// The hits count for little: the more cards are looked for, the more a few
    /// decks have, and all others would seem worse for it.
    pub fn promise(&self, deck: &Listing, hits: u32) -> f64 {
        let about = theme(&deck.name, &self.types)
            .into_iter()
            .chain(deck.tags.iter().flat_map(|t| theme(t, &self.types)))
            .collect();
        self.share(deck.colors, &about, None)
            * f64::from(hits.max(1)).powf(0.25)
            * (1. + popularity(deck.views, 0, deck.comments) / 10.)
    }
}

fn add(sum: &mut (f64, f64), card: &Candidate, times: f64) {
    sum.1 += card.weight * times;
    if card.owned {
        sum.0 += card.weight * times;
    }
}

/// The types a text mentions, in singular or plural.
pub(super) fn theme(text: &str, types: &HashMap<String, usize>) -> BTreeSet<usize> {
    text.split(|c: char| !c.is_alphanumeric() && c != '-')
        .filter(|w| w.starts_with(char::is_uppercase))
        .filter_map(|word| {
            let singular = [
                Some(word.to_string()),
                word.strip_suffix('s').map(str::to_string),
                word.strip_suffix("ves").map(|w| format!("{w}f")),
                word.strip_suffix("ies").map(|w| format!("{w}y")),
                word.strip_suffix("men").map(|w| format!("{w}man")),
            ];
            singular
                .iter()
                .flatten()
                .find_map(|w| types.get(w))
                .copied()
        })
        .collect()
}

/// Every card that's legal in the format, but for the basic lands.
fn candidates(
    conn: &Connection,
    pool: &Pool,
    types: &mut HashMap<String, usize>,
) -> rusqlite::Result<Vec<Candidate>> {
    let legal = format::bit(FORMAT).unwrap_or(0);
    // With a single min(), SQLite takes the other columns from its row. They
    // are the same for every printing of a card.
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT coalesce(oracle_id, id), name, color_identity, coalesce(type_line, ''),
                min(coalesce(edhrec_rank, {UNRANKED})), coalesce(oracle_text, '')
         FROM cards
         WHERE is_default = 1 AND digital = 0 AND legal_formats & ?1 != 0
           AND coalesce(type_line, '') NOT LIKE 'Basic %'
         GROUP BY coalesce(oracle_id, id)"
    ))?;
    let mut rows = stmt.query([legal])?;
    let mut cards = Vec::new();
    while let Some(r) = rows.next()? {
        let oracle_id: String = r.get(0)?;
        let type_line: String = r.get(3)?;
        let rank: f64 = r.get(4)?;
        let owned = pool.has(&oracle_id);
        // Once, however many of its faces have it.
        let subtypes: BTreeSet<usize> = subtypes(&type_line)
            .map(|t| {
                let next = types.len();
                *types.entry(t.to_string()).or_insert(next)
            })
            .collect();
        cards.push(Candidate {
            owned,
            oracle_id,
            name: r.get(1)?,
            identity: r.get(2)?,
            // Flat at the top, or a dozen staples would decide everything.
            weight: 1. / (rank + 100.),
            types: subtypes.into_iter().collect(),
            creature: type_line.contains("Creature"),
            text: if owned { r.get(5)? } else { String::new() },
            rank,
        });
    }
    Ok(cards)
}

/// The kinds of creatures, artifacts and enchantments a type line has. Those
/// of lands are left out: texts name them for their mana.
fn subtypes(type_line: &str) -> impl Iterator<Item = &str> {
    (type_line.split(" // "))
        .filter_map(|face| face.split_once(" — "))
        .filter(|(kind, _)| !kind.contains("Land"))
        .flat_map(|(_, subtypes)| subtypes.split_whitespace())
}

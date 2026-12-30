//! An estimate of a Commander deck's bracket, by the [brackets Wizards of the
//! Coast announced on December 14, 2026][announced]: five of them, from
//! Exhibition to Unlimited, which replaced those of 2025. They are a beta, and
//! change every few months; all there's to change here is in
//! [`Bracket::allows`] and the lists of cards.
//!
//! A bracket is about what a game is meant to be like, which a list of cards
//! can't tell. What it can tell is which brackets the deck is too much for:
//! each has limits. [`estimate`] finds the lowest one whose limits the deck
//! keeps. What's counted, and how:
//!
//! - **Game changers** are those Scryfall says are, so they are as new as the
//!   catalog.
//! - **Permanent fast mana** is a category of them. Scryfall doesn't have those,
//!   so they are listed here ([`FAST_MANA`]).
//! - **Extra turns**, by the rules text: cards that give one to whoever plays
//!   them. One is fine anywhere. More than one card that does is how the
//!   announcement says to tell that a deck means to take several.
//! - **Two-card combos** that make a loop, a lock or a win, by Commander
//!   Spellbook ([`combos::pairs`]). Only if its combos were downloaded.
//! - **Mass land denial** is listed here ([`LAND_DENIAL`]): the rules text says
//!   it in too many ways. So do two-card combos that Commander Spellbook says do
//!   it, unless one of their cards already counts.
//!
//! Exhibition and Battlecruiser have the same limits and differ in what a deck
//! is for, so nothing is ever estimated to be the first.
//!
//! So a deck's bracket can be picked ([`Deck::bracket`]). One above the estimate
//! is as good as the estimate: it says how the deck is meant to play. One whose
//! limits the deck breaks isn't: see [`Estimate::too_much_for`].
//!
//! [`Deck::bracket`]: crate::decks::Deck::bracket
//!
//! [announced]: https://magic.wizards.com/en/news/announcements/commander-brackets-beta-update-december-14-2026

#[cfg(test)]
mod tests;

use rusqlite::Connection;

use crate::combos::{self, Store};
use crate::decks::{DeckCard, DeckList};
use crate::model::Board;

/// Where the brackets are explained.
pub const URL: &str = "https://magic.wizards.com/en/news/announcements/commander-brackets-beta-update-december-14-2026";
/// When these brackets were announced, `YYYY-MM-DD`.
pub const SINCE: &str = "2026-12-14";

/// The game changers of the category "Permanent Fast Mana", by name.
const FAST_MANA: [&str; 12] = [
    "Ancient Tomb",
    "Chrome Mox",
    "Gaea's Cradle",
    "Gemstone Caverns",
    "Grim Monolith",
    "Lion's Eye Diamond",
    "Mana Vault",
    "Mishra's Workshop",
    "Mox Amber",
    "Mox Diamond",
    "Mox Opal",
    "Serra's Sanctum",
];

/// Cards that deny everyone their lands, by name (of the front, or the first
/// half). Wizards has no list, but says what they do: they "regularly destroy,
/// exile, and bounce other lands, keep lands tapped, or change what mana is
/// produced by four or more lands per player without replacing them".
///
/// It's those Scryfall tags with `otag:mass-land-denial` that do so. Left out
/// are those that are about a land or two, a single player, or snow; that only
/// do it with a planeswalker's last ability; that players can avoid, or give up
/// something else for; and that let everyone keep about as many.
const LAND_DENIAL: [&str; 87] = [
    "Acid Rain",
    "Apocalypse",
    "Armageddon",
    "Back to Basics",
    "Balance",
    "Balancing Act",
    "Bearer of the Heavens",
    "Bend or Break",
    "Blood Moon",
    "Boil",
    "Boiling Seas",
    "Boom",
    "Burning Sands",
    "Burning of Xinye",
    "Cataclysm",
    "Catastrophe",
    "Choke",
    "Cleansing",
    "Contamination",
    "Conversion",
    "Curse of Marit Lage",
    "Death Cloud",
    "Decree of Annihilation",
    "Desolation",
    "Desolation Angel",
    "Destructive Flow",
    "Destructive Force",
    "Devastating Dreams",
    "Devastation",
    "Dimensional Breach",
    "Earthlink",
    "Epicenter",
    "Fall of the Thran",
    "Flashfires",
    "Glaciers",
    "Global Ruin",
    "Hall of Gemstone",
    "Harbinger of the Seas",
    "Hokori, Dust Drinker",
    "Illusionary Terrain",
    "Impending Disaster",
    "Infernal Darkness",
    "Jokulhaups",
    "Keldon Firebombers",
    "Land Equilibrium",
    "Limited Resources",
    "Magus of the Balance",
    "Magus of the Moon",
    "Mana Breach",
    "Mana Vortex",
    "Mist of Stagnation",
    "Myojin of Infinite Rage",
    "Naked Singularity",
    "Obliterate",
    "Omen of Fire",
    "Overburden",
    "Quicksilver Fountain",
    "Ravages of War",
    "Razia's Purification",
    "Reality Twist",
    "Realm Razer",
    "Restore Balance",
    "Rising Waters",
    "Ritual of Subdual",
    "Ruination",
    "Rumbling Crescendo",
    "Soulscour",
    "Stasis",
    "Static Orb",
    "Stench of Evil",
    "Stoneshaker Shaman",
    "Storm Cauldron",
    "Sunder",
    "Sway of the Stars",
    "Tectonic Break",
    "Temporal Distortion",
    "Thoughts of Ruin",
    "Tsunami",
    "Upheaval",
    "Wake of Destruction",
    "Wildfire",
    "Winter Moon",
    "Winter Orb",
    "Worldfire",
    "Worldpurge",
    "Worldslayer",
    "Zhao, the Moon Slayer",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Bracket {
    Exhibition = 1,
    Battlecruiser,
    Clash,
    HighPower,
    Unlimited,
}

impl Bracket {
    pub const ALL: [Bracket; 5] = [
        Bracket::Exhibition,
        Bracket::Battlecruiser,
        Bracket::Clash,
        Bracket::HighPower,
        Bracket::Unlimited,
    ];

    pub fn number(self) -> u8 {
        self as u8
    }

    pub fn from_number(number: i64) -> Option<Bracket> {
        (Bracket::ALL.into_iter()).find(|b| i64::from(b.number()) == number)
    }

    pub fn name(self) -> &'static str {
        match self {
            Bracket::Exhibition => "Exhibition",
            Bracket::Battlecruiser => "Battlecruiser",
            Bracket::Clash => "Clash",
            Bracket::HighPower => "High-Power",
            Bracket::Unlimited => "Unlimited",
        }
    }

    /// How long a game is meant to take.
    pub fn pace(self) -> &'static str {
        match self {
            Bracket::Exhibition => "Around 9 turns of setup before losing",
            Bracket::Battlecruiser => "Around 8 turns of setup before losing",
            Bracket::Clash => "Around 7 turns of setup before losing",
            Bracket::HighPower => "Around 5 turns of setup before losing",
            Bracket::Unlimited => "Games could end on any turn",
        }
    }

    /// How many a deck can have; `None` for any number.
    pub fn allows(self, kind: Kind) -> Option<u32> {
        use Kind::*;
        match (self, kind) {
            (Bracket::Unlimited, _) => None,
            (_, LandDenial) => Some(0),
            (Bracket::HighPower, GameChangers) => Some(6),
            (Bracket::HighPower, FastMana) => Some(3),
            (Bracket::HighPower, ExtraTurns | Combos) => None,
            (_, ExtraTurns) => Some(1),
            (Bracket::Clash, GameChangers) => Some(3),
            (_, GameChangers | FastMana | Combos) => Some(0),
        }
    }
}

/// What the brackets have limits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    GameChangers,
    /// These are [`Kind::GameChangers`] as well.
    FastMana,
    /// Cards that give one or more.
    ExtraTurns,
    /// Of two cards.
    Combos,
    /// Cards that deny everyone their lands, and combos that do so of cards that
    /// don't by themselves. The latter are [`Kind::Combos`] as well.
    LandDenial,
}

impl Kind {
    /// The lowest bracket for a deck with this many. Not
    /// [`Bracket::Exhibition`], which is no different here.
    fn least(self, count: u32) -> Bracket {
        (Bracket::ALL.into_iter().skip(1))
            .find(|b| b.allows(self).is_none_or(|most| count <= most))
            .unwrap_or(Bracket::Unlimited)
    }
}

/// Something in a deck that the brackets have a limit for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub kind: Kind,
    /// Copies, or combos. Never 0.
    pub count: u32,
    /// The names of the cards, or for a combo those of both, as in the deck.
    pub what: Vec<String>,
    /// The lowest bracket that allows it.
    pub least: Bracket,
}

impl Finding {
    fn new(kind: Kind, count: u32, what: Vec<String>) -> Option<Finding> {
        (count > 0).then(|| Finding {
            kind,
            count,
            what,
            least: kind.least(count),
        })
    }

    /// "4 game changers". Fast mana is said to be some of those, so it goes
    /// after them.
    pub fn title(&self) -> String {
        match self.kind {
            Kind::FastMana => format!("{} of them fast mana", self.count),
            _ => self.name(),
        }
    }

    /// The same, but fast mana can stand on its own.
    fn name(&self) -> String {
        let (one, many) = match self.kind {
            Kind::GameChangers => ("game changer", "game changers"),
            Kind::FastMana => ("permanent fast mana card", "permanent fast mana cards"),
            Kind::ExtraTurns => ("extra-turn card", "extra-turn cards"),
            Kind::Combos => ("two-card combo", "two-card combos"),
            Kind::LandDenial => ("source of mass land denial", "sources of mass land denial"),
        };
        format!(
            "{} {}",
            self.count,
            if self.count == 1 { one } else { many }
        )
    }

    /// Whether it's more than `bracket` allows.
    pub fn too_much_for(&self, bracket: Bracket) -> bool {
        (bracket.allows(self.kind)).is_some_and(|most| self.count > most)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Estimate {
    /// The lowest one that allows everything found.
    pub bracket: Bracket,
    /// In the order of [`Kind`].
    pub found: Vec<Finding>,
    /// Whether two-card combos were looked for. Without, the deck may be too
    /// much for the bracket.
    pub combos_known: bool,
}

impl Estimate {
    fn new(found: Vec<Finding>, combos_known: bool) -> Self {
        let least = found.iter().map(|f| f.least).max();
        Estimate {
            bracket: least.unwrap_or(Bracket::Battlecruiser),
            found,
            combos_known,
        }
    }

    /// What the deck has more of than `bracket` allows, like "4 game changers
    /// (up to 3 allowed)". Empty if it can be in that bracket.
    pub fn too_much_for(&self, bracket: Bracket) -> Vec<String> {
        let over = self.found.iter().filter(|f| f.too_much_for(bracket));
        over.map(|f| match bracket.allows(f.kind) {
            Some(most) if most > 0 => format!("{} (up to {most} allowed)", f.name()),
            _ => format!("{} (none allowed)", f.name()),
        })
        .collect()
    }
}

/// The bracket of a deck, by its main deck, commanders and companion. `None`
/// for those that brackets aren't for: of other formats, and without cards.
/// Without a format, a deck is taken for a Commander deck if it has a
/// commander or a game changer.
///
/// `conn` is a connection to the user's database, `store` where Commander
/// Spellbook's combos are, if they were downloaded.
pub fn estimate(
    conn: &Connection,
    store: Option<&Store>,
    list: &DeckList,
) -> Result<Option<Estimate>, combos::Error> {
    let cards: Vec<&DeckCard> = (list.cards.iter())
        .filter(|c| !matches!(c.board, Board::Sideboard | Board::Maybe))
        .collect();
    let game_changer = |c: &DeckCard| c.card.as_ref().is_some_and(|c| c.game_changer);
    let applies = match list.deck.format.as_deref() {
        Some(format) => format == "commander" && !cards.is_empty(),
        None => (cards.iter()).any(|c| c.board == Board::Commander || game_changer(c)),
    };
    if !applies {
        return Ok(None);
    }

    let turns = extra_turn_cards(conn, &cards)?;
    // Those cards, and what else there's of that kind.
    let with = |kind: Kind, is: &dyn Fn(&DeckCard) -> bool, more: Vec<String>| {
        let found = || cards.iter().filter(|c| is(c));
        let mut names: Vec<String> = found().map(|c| name(c).to_string()).collect();
        // Several printings of one.
        names.sort();
        names.dedup();
        let count = found().map(|c| c.quantity).sum::<u32>() + more.len() as u32;
        names.extend(more);
        Finding::new(kind, count, names)
    };
    let of = |kind: Kind, is: &dyn Fn(&DeckCard) -> bool| with(kind, is, Vec::new());
    let combos = match store {
        Some(store) if store.info()?.is_some() => Some(combos::pairs(store, list)?),
        _ => None,
    };
    let pair = |c: &combos::Combo| {
        let names: Vec<&str> = c.cards.iter().map(|c| c.name.as_str()).collect();
        names.join(" + ")
    };
    let denies_lands = |name: &str| LAND_DENIAL.contains(&front(name));
    let denying: Vec<String> = (combos.iter().flatten())
        .filter(|c| c.denies_lands() && !c.cards.iter().any(|c| denies_lands(&c.name)))
        .map(pair)
        .collect();
    let found = [
        of(Kind::GameChangers, &game_changer),
        of(Kind::FastMana, &|c| {
            game_changer(c) && FAST_MANA.contains(&front(name(c)))
        }),
        of(Kind::ExtraTurns, &|c| turns.contains(&c.oracle_id)),
        (combos.as_ref()).and_then(|combos| {
            let what = combos.iter().map(pair).collect();
            Finding::new(Kind::Combos, combos.len() as u32, what)
        }),
        with(Kind::LandDenial, &|c| denies_lands(name(c)), denying),
    ];
    let found = found.into_iter().flatten().collect();
    Ok(Some(Estimate::new(found, combos.is_some())))
}

/// Empty if the catalog doesn't have it.
fn name(card: &DeckCard) -> &str {
    card.card.as_ref().map_or("", |c| &c.name)
}

/// Some printings have the name on both sides.
fn front(name: &str) -> &str {
    name.split(" // ").next().unwrap_or(name)
}

/// The Oracle ids of the cards that give whoever plays them extra turns.
fn extra_turn_cards(conn: &Connection, cards: &[&DeckCard]) -> rusqlite::Result<Vec<String>> {
    let ids: Vec<&str> = cards.iter().map(|c| c.oracle_id.as_str()).collect();
    let mut stmt = conn.prepare_cached(
        "SELECT oracle_id, max(oracle_text_plain) FROM cards
         WHERE oracle_id IN (SELECT value FROM json_each(?1))
           AND oracle_text_plain LIKE '%extra turn%'
         GROUP BY oracle_id",
    )?;
    let mut rows = stmt.query([serde_json::Value::from(ids).to_string()])?;
    let mut found = Vec::new();
    while let Some(r) = rows.next()? {
        if gives_extra_turn(&r.get::<_, String>(1)?) {
            found.push(r.get(0)?);
        }
    }
    Ok(found)
}

/// Whether a rules text (without reminders) has whoever plays the card take an
/// extra turn, or any player they like. Not if it's an opponent, nor if it's
/// about those others take.
fn gives_extra_turn(text: &str) -> bool {
    let text = text.to_lowercase();
    text.match_indices("extra turn").any(|(at, _)| {
        // "… target player takes two"
        let mut before = text[..at].split_whitespace().rev();
        let _how_many = before.next();
        if !matches!(before.next(), Some("take" | "takes")) {
            return false;
        }
        let who = before.next().unwrap_or_default();
        let whose = before.next().unwrap_or_default();
        who != "opponent" && who != "they" && (whose, who) != ("that", "player")
    })
}

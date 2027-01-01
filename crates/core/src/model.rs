//! Types shared across the core and exposed to UIs.

/// Color bitmasks as stored in `cards.colors` / `cards.color_identity`.
/// Colorless is `0`.
pub mod color {
    pub const W: u8 = 1;
    pub const U: u8 = 2;
    pub const B: u8 = 4;
    pub const R: u8 = 8;
    pub const G: u8 = 16;
    pub const ALL: u8 = W | U | B | R | G;
    /// Colorless mana `{C}`; only used in `cards.produced_mana`, never in
    /// `colors`/`color_identity`.
    pub const C: u8 = 32;

    /// Bitmask from Scryfall color letters (`["W", "U"]`). Unknown letters are ignored.
    pub fn from_letters<'a>(letters: impl IntoIterator<Item = &'a str>) -> u8 {
        letters.into_iter().fold(0, |mask, l| {
            mask | match l {
                "W" | "w" => W,
                "U" | "u" => U,
                "B" | "b" => B,
                "R" | "r" => R,
                "G" | "g" => G,
                _ => 0,
            }
        })
    }
}

/// A card as shown in a search result list.
#[derive(Debug, Clone, PartialEq)]
pub struct CardSummary {
    /// Scryfall printing id.
    pub id: String,
    pub oracle_id: Option<String>,
    pub name: String,
    pub mana_cost: Option<String>,
    pub type_line: Option<String>,
    pub set_code: String,
    pub collector_number: String,
    pub rarity: String,
    pub set_name: String,
    /// `YYYY-MM-DD`.
    pub released_at: String,
    pub prices: Prices,
    pub image_normal: Option<String>,
    /// On Commander's list of cards that raise a deck's bracket.
    pub game_changer: bool,
    /// What its foil looks like, if it's made in foil.
    pub foiling: Foiling,
}

/// Market prices of one printing, from Scryfall at import time.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Prices {
    pub usd: Option<f64>,
    pub usd_foil: Option<f64>,
    pub eur: Option<f64>,
    pub eur_foil: Option<f64>,
    pub tix: Option<f64>,
}

impl Prices {
    /// On a marketplace, in its currency, for a finish (etched counts as foil).
    pub fn on(&self, market: Marketplace, finish: Finish) -> Option<f64> {
        let (nonfoil, foil) = match market {
            Marketplace::TcgPlayer => (self.usd, self.usd_foil),
            Marketplace::Cardmarket => (self.eur, self.eur_foil),
        };
        match finish {
            Finish::Nonfoil => nonfoil,
            Finish::Foil | Finish::Etched => foil,
        }
    }
}

/// Where paper cards are sold. The one picked decides whose prices count.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Marketplace {
    #[default]
    TcgPlayer,
    Cardmarket,
}

impl Marketplace {
    pub const ALL: [Marketplace; 2] = [Marketplace::TcgPlayer, Marketplace::Cardmarket];

    /// Stored key; **never rename**.
    pub fn as_str(self) -> &'static str {
        match self {
            Marketplace::TcgPlayer => "tcgplayer",
            Marketplace::Cardmarket => "cardmarket",
        }
    }

    pub fn from_key(key: &str) -> Option<Marketplace> {
        Marketplace::ALL.into_iter().find(|m| m.as_str() == key)
    }

    /// As it writes itself.
    pub fn name(self) -> &'static str {
        match self {
            Marketplace::TcgPlayer => "TCGplayer",
            Marketplace::Cardmarket => "Cardmarket",
        }
    }

    pub fn currency(self) -> Currency {
        match self {
            Marketplace::TcgPlayer => Currency::Usd,
            Marketplace::Cardmarket => Currency::Eur,
        }
    }

    /// The columns of `cards` with its prices: nonfoil, then foil.
    pub(crate) fn columns(self) -> (&'static str, &'static str) {
        match self {
            Marketplace::TcgPlayer => ("usd", "usd_foil"),
            Marketplace::Cardmarket => ("eur", "eur_foil"),
        }
    }

    /// The page with what it has of the card called `name`.
    pub fn search_url(self, name: &str) -> String {
        // Neither writes the halves of a split card like Scryfall does.
        let name = encode(&name.replace(" // ", " "));
        match self {
            Marketplace::TcgPlayer => format!(
                "https://www.tcgplayer.com/search/magic/product?productLineName=magic&q={name}"
            ),
            Marketplace::Cardmarket => {
                format!("https://www.cardmarket.com/en/Magic/Products/Search?searchString={name}")
            }
        }
    }
}

/// `text` as a value in a URL's query.
pub(crate) fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                char::from(b).to_string()
            }
            b' ' => "+".into(),
            b => format!("%{b:02X}"),
        })
        .collect()
}

/// A price currency, as Scryfall reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Currency {
    Usd,
    Eur,
    /// MTGO event tickets.
    Tix,
}

impl Currency {
    pub const ALL: [Currency; 3] = [Currency::Usd, Currency::Eur, Currency::Tix];

    /// Stored key; **never rename**.
    pub fn as_str(self) -> &'static str {
        match self {
            Currency::Usd => "usd",
            Currency::Eur => "eur",
            Currency::Tix => "tix",
        }
    }

    pub fn from_key(key: &str) -> Option<Currency> {
        Currency::ALL.into_iter().find(|c| c.as_str() == key)
    }
}

/// Game formats and their legality bitmasks, as stored in
/// `cards.legal_formats`, `cards.banned_formats` and `cards.restricted_formats`.
///
/// Bit `i` stands for `ALL[i]`. **Append only**: never reorder or remove
/// entries, or stored masks change meaning. (The catalog is rebuilt from
/// Scryfall on import, so a new format just needs appending and a re-import.)
pub mod format {
    /// Scryfall format keys, in bit order.
    pub const ALL: &[&str] = &[
        "standard",
        "future",
        "historic",
        "timeless",
        "gladiator",
        "pioneer",
        "modern",
        "legacy",
        "pauper",
        "vintage",
        "penny",
        "commander",
        "oathbreaker",
        "standardbrawl",
        "brawl",
        "alchemy",
        "paupercommander",
        "duel",
        "oldschool",
        "premodern",
        "predh",
        "competitivebrawl",
        "tlr",
    ];

    /// The main constructed and casual formats, in display order: what a
    /// compact legality list shows.
    pub const MAIN: &[&str] = &[
        "standard",
        "pioneer",
        "modern",
        "legacy",
        "vintage",
        "pauper",
        "commander",
    ];

    /// Human-readable name for a Scryfall format key (case-insensitive), or
    /// `None` if unknown.
    pub fn display_name(key: &str) -> Option<&'static str> {
        Some(match key.to_ascii_lowercase().as_str() {
            "standard" => "Standard",
            "future" => "Future Standard",
            "historic" => "Historic",
            "timeless" => "Timeless",
            "gladiator" => "Gladiator",
            "pioneer" => "Pioneer",
            "modern" => "Modern",
            "legacy" => "Legacy",
            "pauper" => "Pauper",
            "vintage" => "Vintage",
            "penny" => "Penny Dreadful",
            "commander" => "Commander",
            "oathbreaker" => "Oathbreaker",
            "standardbrawl" => "Standard Brawl",
            "brawl" => "Brawl",
            "alchemy" => "Alchemy",
            "paupercommander" => "Pauper Commander",
            "duel" => "Duel Commander",
            "oldschool" => "Old School",
            "premodern" => "Premodern",
            "predh" => "PreDH",
            "competitivebrawl" => "Competitive Brawl",
            "tlr" => "Tiny Leaders",
            _ => return None,
        })
    }

    /// Bit for a Scryfall format key (case-insensitive), or `None` if unknown.
    pub fn bit(name: &str) -> Option<u32> {
        ALL.iter()
            .position(|f| f.eq_ignore_ascii_case(name))
            .map(|i| 1 << i)
    }

    /// A card's status in one format, decoded from the three masks.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Status {
        Legal,
        NotLegal,
        Banned,
        Restricted,
    }

    pub fn status(bit: u32, legal: u32, banned: u32, restricted: u32) -> Status {
        if restricted & bit != 0 {
            Status::Restricted
        } else if banned & bit != 0 {
            Status::Banned
        } else if legal & bit != 0 {
            Status::Legal
        } else {
            Status::NotLegal
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn every_format_has_a_display_name() {
            for f in super::ALL {
                assert!(super::display_name(f).is_some(), "{f}");
            }
            assert_eq!(
                super::display_name("PAUPERCOMMANDER"),
                Some("Pauper Commander")
            );
            assert_eq!(super::display_name("nope"), None);
            for f in super::MAIN {
                assert!(super::ALL.contains(f), "{f}");
            }
        }

        #[test]
        fn fits_in_u32_and_unique() {
            assert!(super::ALL.len() <= 32);
            let mut v = super::ALL.to_vec();
            v.sort();
            v.dedup();
            assert_eq!(v.len(), super::ALL.len());
        }
    }
}

/// Text normalization shared by the importer (stored `*_folded` columns) and
/// search (query values), so both sides fold identically.
pub mod text {
    use unicode_normalization::UnicodeNormalization;

    /// Search key for a name: lowercase letters and digits only. Diacritics
    /// are stripped, ligatures expanded, and everything else (spaces,
    /// apostrophes, hyphens, commas, `//`) dropped: `"All-Fates Scroll"` →
    /// `"allfatesscroll"`, so `allfates`, `all fates` and `all-fates` all find it.
    ///
    /// Changing this changes stored `*_folded` values; append a
    /// `Migration::Refold` in `crate::db` so existing catalogs follow.
    pub fn fold(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for c in s.nfkd() {
            match c {
                'Æ' | 'æ' => out.push_str("ae"),
                'Œ' | 'œ' => out.push_str("oe"),
                'ß' => out.push_str("ss"),
                c if c.is_alphanumeric() => out.extend(c.to_lowercase()),
                _ => {}
            }
        }
        out
    }

    /// `"common"` → `"Common"`.
    pub fn capitalized(word: &str) -> String {
        let mut letters = word.chars();
        (letters.next()).map_or_else(String::new, |first| {
            first.to_uppercase().chain(letters).collect()
        })
    }

    #[cfg(test)]
    mod tests {
        use super::fold;

        #[test]
        fn folds() {
            assert_eq!(fold("Æther Vial"), "aethervial");
            assert_eq!(fold("Lim-Dûl's Vault"), "limdulsvault");
            assert_eq!(fold("Y’shtola, Night’s Blessed"), "yshtolanightsblessed");
            assert_eq!(fold("All-Fates Scroll"), "allfatesscroll");
            assert_eq!(fold("Jötun Grunt"), "jotungrunt");
            assert_eq!(fold("Fire // Ice"), "fireice");
            assert_eq!(fold("+2 Mace"), "2mace");
            assert_eq!(fold("Borrowing 100,000 Arrows"), "borrowing100000arrows");
            assert_eq!(fold(" -'// "), "");
        }
    }
}

/// Where a card sits in a deck. Stored as [`Board::as_str`] in
/// `deck_cards.board`; **never rename the stored keys**.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Board {
    /// The deck itself (Arena's "Deck", MTGO's main list).
    #[default]
    Main,
    Sideboard,
    /// The commander(s) / oathbreaker and signature spell of a
    /// commander-style deck.
    Commander,
    Companion,
    /// Cards being considered; never counted or checked for legality.
    Maybe,
}

impl Board {
    /// Every board, in display order.
    pub const ALL: [Board; 5] = [
        Board::Commander,
        Board::Companion,
        Board::Main,
        Board::Sideboard,
        Board::Maybe,
    ];

    /// Storage key.
    pub fn as_str(self) -> &'static str {
        match self {
            Board::Main => "main",
            Board::Sideboard => "side",
            Board::Commander => "commander",
            Board::Companion => "companion",
            Board::Maybe => "maybe",
        }
    }

    /// Inverse of [`Board::as_str`].
    pub fn from_key(key: &str) -> Option<Board> {
        Board::ALL.into_iter().find(|b| b.as_str() == key)
    }

    /// Human-readable name ("Sideboard").
    pub fn display_name(self) -> &'static str {
        match self {
            Board::Main => "Main deck",
            Board::Sideboard => "Sideboard",
            Board::Commander => "Commander",
            Board::Companion => "Companion",
            Board::Maybe => "Maybeboard",
        }
    }
}

/// A physical card's finish, as in Scryfall's `finishes`. Stored as
/// [`Finish::as_str`]; **never rename the stored keys**.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Finish {
    #[default]
    Nonfoil,
    Foil,
    Etched,
}

impl Finish {
    pub const ALL: [Finish; 3] = [Finish::Nonfoil, Finish::Foil, Finish::Etched];

    pub fn as_str(self) -> &'static str {
        match self {
            Finish::Nonfoil => "nonfoil",
            Finish::Foil => "foil",
            Finish::Etched => "etched",
        }
    }

    pub fn from_key(key: &str) -> Option<Finish> {
        Finish::ALL.into_iter().find(|f| f.as_str() == key)
    }

    /// The finishes in a `cards.finishes` column, a JSON array of keys. Empty
    /// if it isn't known which there are.
    pub fn list(json: &str) -> Vec<Finish> {
        (Finish::ALL.into_iter())
            .filter(|f| json.contains(&format!("\"{}\"", f.as_str())))
            .collect()
    }

    /// What a card is unless someone says so: nonfoil, or the first finish of
    /// a printing (see [`Finish::list`]) that isn't made in it.
    pub fn usual(finishes: &[Finish]) -> Finish {
        if finishes.contains(&Finish::Nonfoil) {
            Finish::Nonfoil
        } else {
            finishes.first().copied().unwrap_or_default()
        }
    }

    /// Human-readable name ("Foil").
    pub fn display_name(self) -> &'static str {
        match self {
            Finish::Nonfoil => "Nonfoil",
            Finish::Foil => "Foil",
            Finish::Etched => "Etched foil",
        }
    }
}

/// What a foil looks like. Newer sets have foils of their own besides the
/// traditional one; those that look alike are one here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Foiling {
    #[default]
    Traditional,
    /// Matte, with fine glitter.
    Etched,
    /// Without colors of its own.
    Silver,
    Gilded,
    /// Bands in strong colors.
    Rainbow,
    /// Streaks across the card.
    Surge,
    /// Thin rings that overlap.
    Ripple,
    /// Marbled swirls.
    Halo,
    /// Stars and planets.
    Galaxy,
    /// A dragon's scales.
    Dragonscale,
    /// Fine lines to feel, along with the art.
    Textured,
    /// With a pattern that the card's picture already shows.
    Pictured,
}

impl Foiling {
    pub const ALL: [Foiling; 12] = [
        Foiling::Traditional,
        Foiling::Etched,
        Foiling::Silver,
        Foiling::Gilded,
        Foiling::Rainbow,
        Foiling::Surge,
        Foiling::Ripple,
        Foiling::Halo,
        Foiling::Galaxy,
        Foiling::Dragonscale,
        Foiling::Textured,
        Foiling::Pictured,
    ];

    /// That of a printing's foils. Its `promo_types` are a JSON array of
    /// Scryfall's names.
    pub fn of_printing(set_code: &str, released_at: &str, promo_types: &str) -> Foiling {
        let named = |name| {
            Some(match name {
                "surgefoil" => Foiling::Surge,
                "galaxyfoil" => Foiling::Galaxy,
                "halofoil" => Foiling::Halo,
                "ripplefoil" => Foiling::Ripple,
                "dragonscalefoil" => Foiling::Dragonscale,
                "textured" => Foiling::Textured,
                "silverfoil" | "silverscroll" => Foiling::Silver,
                "gilded" | "gleaminggold" | "firstplacefoil" => Foiling::Gilded,
                "rainbowfoil" | "doublerainbow" => Foiling::Rainbow,
                "chocobotrackfoil" | "stepandcompleat" | "confettifoil" | "manafoil"
                | "fracturefoil" | "facetfoil" | "dazzlefoil" | "cosmicfoil"
                | "singularityfoil" | "oilslick" | "raisedfoil" | "embossed" => Foiling::Pictured,
                _ => return None,
            })
        };
        let foiling = (promo_types.split('"').find_map(named)).unwrap_or_default();
        // Of these, Scryfall has pictures both with the pattern and without.
        // Which ones is from looking at them.
        let pictured = match foiling {
            Foiling::Surge => {
                ["40k", "t40k", "pf23", "hob", "hoc", "trk", "ttrk", "ttrc"].contains(&set_code)
            }
            Foiling::Halo => set_code != "sld" || released_at >= "2024",
            Foiling::Galaxy => released_at < "2024",
            _ => false,
        };
        if pictured { Foiling::Pictured } else { foiling }
    }

    /// What's on a copy in `finish` of a printing with these foils.
    pub fn on(self, finish: Finish) -> Option<Foiling> {
        match finish {
            Finish::Nonfoil => None,
            Finish::Foil => Some(self),
            Finish::Etched => Some(Foiling::Etched),
        }
    }
}

/// A physical card's condition (TCGplayer's scale). Stored as
/// [`Condition::as_str`]; **never rename the stored keys**.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Condition {
    #[default]
    NearMint,
    LightlyPlayed,
    ModeratelyPlayed,
    HeavilyPlayed,
    Damaged,
}

impl Condition {
    pub const ALL: [Condition; 5] = [
        Condition::NearMint,
        Condition::LightlyPlayed,
        Condition::ModeratelyPlayed,
        Condition::HeavilyPlayed,
        Condition::Damaged,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Condition::NearMint => "nm",
            Condition::LightlyPlayed => "lp",
            Condition::ModeratelyPlayed => "mp",
            Condition::HeavilyPlayed => "hp",
            Condition::Damaged => "dmg",
        }
    }

    pub fn from_key(key: &str) -> Option<Condition> {
        Condition::ALL.into_iter().find(|c| c.as_str() == key)
    }

    /// Short label ("NM").
    pub fn label(self) -> &'static str {
        match self {
            Condition::NearMint => "NM",
            Condition::LightlyPlayed => "LP",
            Condition::ModeratelyPlayed => "MP",
            Condition::HeavilyPlayed => "HP",
            Condition::Damaged => "DMG",
        }
    }
}

#[cfg(test)]
mod user_key_tests {
    use super::{Board, Condition, Finish};

    #[test]
    fn the_usual_finish() {
        assert_eq!(Finish::usual(&[]), Finish::Nonfoil);
        assert_eq!(Finish::usual(&Finish::ALL), Finish::Nonfoil);
        assert_eq!(
            Finish::usual(&Finish::list("[\"etched\",\"foil\"]")),
            Finish::Foil
        );
    }

    #[test]
    fn keys_round_trip() {
        for b in Board::ALL {
            assert_eq!(Board::from_key(b.as_str()), Some(b));
        }
        for f in Finish::ALL {
            assert_eq!(Finish::from_key(f.as_str()), Some(f));
            assert_eq!(Finish::list(&format!("[\"{}\"]", f.as_str())), [f]);
        }
        for c in Condition::ALL {
            assert_eq!(Condition::from_key(c.as_str()), Some(c));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marketplaces_search_by_name() {
        assert_eq!(
            Marketplace::TcgPlayer.search_url("Lim-Dûl's Vault"),
            "https://www.tcgplayer.com/search/magic/product?productLineName=magic&q=Lim-D%C3%BBl%27s+Vault"
        );
        assert_eq!(
            Marketplace::Cardmarket.search_url("Fire // Ice"),
            "https://www.cardmarket.com/en/Magic/Products/Search?searchString=Fire+Ice"
        );
    }

    #[test]
    fn foils_differ_by_printing_and_finish() {
        let of = |promo_types| Foiling::of_printing("ltr", "2023-06-23", promo_types);
        assert_eq!(of("[]"), Foiling::Traditional);
        assert_eq!(of("[\"prerelease\",\"datestamped\"]"), Foiling::Traditional);
        assert_eq!(of("[\"boosterfun\",\"surgefoil\"]"), Foiling::Surge);
        let on = |finish| Foiling::Surge.on(finish);
        assert_eq!(
            Finish::ALL.map(on),
            [None, Some(Foiling::Surge), Some(Foiling::Etched)]
        );
    }

    #[test]
    fn a_pattern_that_the_picture_shows_is_not_drawn_again() {
        let of = |set_code, released_at, name| {
            Foiling::of_printing(set_code, released_at, &format!("[\"{name}\"]"))
        };
        // Paw prints, and Phyrexian symbols.
        let chocobo = of("fin", "2025-06-13", "chocobotrackfoil");
        assert_eq!(chocobo, Foiling::Pictured);
        let phyrexian = of("one", "2023-02-10", "stepandcompleat");
        assert_eq!(phyrexian, Foiling::Pictured);

        // The same foil with either kind of picture.
        for (name, drawn, shown) in [
            ("surgefoil", ("ltc", "2023-11-03"), ("hoc", "2026-08-14")),
            ("halofoil", ("sld", "2023-04-23"), ("sld", "2026-11-30")),
            ("galaxyfoil", ("eos", "2025-08-01"), ("unf", "2022-10-07")),
        ] {
            assert_ne!(of(drawn.0, drawn.1, name), Foiling::Pictured, "{name}");
            assert_eq!(of(shown.0, shown.1, name), Foiling::Pictured, "{name}");
        }
    }

    #[test]
    fn prices_go_by_marketplace_and_finish() {
        let prices = Prices {
            usd: Some(1.),
            usd_foil: Some(2.),
            eur: Some(3.),
            eur_foil: Some(4.),
            tix: Some(5.),
        };
        let on = |market| Finish::ALL.map(|finish| prices.on(market, finish));
        assert_eq!(on(Marketplace::TcgPlayer), [Some(1.), Some(2.), Some(2.)]);
        assert_eq!(on(Marketplace::Cardmarket), [Some(3.), Some(4.), Some(4.)]);
        for market in Marketplace::ALL {
            assert_eq!(Marketplace::from_key(market.as_str()), Some(market));
        }
    }
}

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
    pub image_normal: Option<String>,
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

    /// Lowercase, strip diacritics and expand ligatures: `"Æther Vial"` →
    /// `"aether vial"`, `"Lim-Dûl"` → `"lim-dul"`. Punctuation is kept.
    pub fn fold(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for c in s.nfkd() {
            match c {
                'Æ' | 'æ' => out.push_str("ae"),
                'Œ' | 'œ' => out.push_str("oe"),
                'ß' => out.push_str("ss"),
                c if unicode_normalization::char::is_combining_mark(c) => {}
                c => out.extend(c.to_lowercase()),
            }
        }
        out
    }

    #[cfg(test)]
    mod tests {
        use super::fold;

        #[test]
        fn folds() {
            assert_eq!(fold("Æther Vial"), "aether vial");
            assert_eq!(fold("Lim-Dûl's Vault"), "lim-dul's vault");
            assert_eq!(fold("Jötun Grunt"), "jotun grunt");
            assert_eq!(fold("Fire // Ice"), "fire // ice");
        }
    }
}

//! The subset of Scryfall's card object that the catalog stores.
//!
//! Everything not listed here is skipped by serde without being materialised.
//! A few fields are converted while parsing to avoid intermediate allocations:
//! colors and legalities straight to bitmasks, keywords straight to their JSON
//! column text.

use std::fmt;

use serde::Deserialize;
use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};

use crate::model::{color, format};

#[derive(Debug, Deserialize)]
pub(super) struct Card {
    pub id: String,
    pub oracle_id: Option<String>,
    pub name: String,
    pub lang: String,
    pub layout: String,
    pub mana_cost: Option<String>,
    pub cmc: Option<f64>,
    pub type_line: Option<String>,
    pub oracle_text: Option<String>,
    pub power: Option<String>,
    pub toughness: Option<String>,
    pub loyalty: Option<String>,
    pub defense: Option<String>,
    pub colors: Option<ColorMask>,
    pub color_identity: Option<ColorMask>,
    pub keywords: Option<JsonArray>,
    pub legalities: Option<Legalities>,
    #[serde(rename = "set")]
    pub set_code: String,
    pub set_name: String,
    pub collector_number: String,
    pub rarity: String,
    pub released_at: String,
    pub artist: Option<String>,
    #[serde(default)]
    pub digital: bool,
    pub prices: Option<Prices>,
    pub edhrec_rank: Option<i64>,
    pub image_uris: Option<ImageUris>,
    pub card_faces: Option<Vec<Face>>,
    pub flavor_text: Option<String>,
    pub watermark: Option<String>,
    #[serde(default)]
    pub frame: String,
    pub frame_effects: Option<JsonArray>,
    #[serde(default)]
    pub border_color: String,
    pub security_stamp: Option<String>,
    pub finishes: Option<JsonArray>,
    pub games: Option<JsonArray>,
    pub promo_types: Option<JsonArray>,
    pub produced_mana: Option<ManaMask>,
    pub color_indicator: Option<ColorMask>,
    #[serde(default)]
    pub set_type: String,
    #[serde(default)]
    pub full_art: bool,
    #[serde(default)]
    pub textless: bool,
    #[serde(default)]
    pub oversized: bool,
    #[serde(default)]
    pub highres_image: bool,
    #[serde(default)]
    pub promo: bool,
    #[serde(default)]
    pub reprint: bool,
    #[serde(default)]
    pub reserved: bool,
    #[serde(default)]
    pub game_changer: bool,
    #[serde(default)]
    pub booster: bool,
    #[serde(default)]
    pub story_spotlight: bool,
    #[serde(default)]
    pub variation: bool,
    #[serde(default)]
    pub content_warning: bool,
    pub illustration_id: Option<String>,
    pub artist_ids: Option<Vec<String>>,
    pub penny_rank: Option<i64>,
    pub preview: Option<Preview>,
    pub image_updated_at: Option<String>,
    #[serde(default)]
    pub all_parts: RelatedCards,
}

#[derive(Debug, Deserialize)]
pub(super) struct Face {
    pub name: String,
    pub oracle_id: Option<String>,
    pub mana_cost: Option<String>,
    pub cmc: Option<f64>,
    pub type_line: Option<String>,
    pub oracle_text: Option<String>,
    pub power: Option<String>,
    pub toughness: Option<String>,
    pub loyalty: Option<String>,
    pub defense: Option<String>,
    pub colors: Option<ColorMask>,
    pub image_uris: Option<ImageUris>,
    pub flavor_text: Option<String>,
    pub watermark: Option<String>,
    pub artist: Option<String>,
    pub color_indicator: Option<ColorMask>,
    pub illustration_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct Preview {
    pub source: Option<String>,
    pub previewed_at: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct Prices {
    pub usd: Option<String>,
    pub usd_foil: Option<String>,
    pub eur: Option<String>,
    pub eur_foil: Option<String>,
    pub tix: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ImageUris {
    pub small: Option<String>,
    pub normal: Option<String>,
    pub large: Option<String>,
    pub art_crop: Option<String>,
}

/// A Scryfall color array (`["W", "U"]`) as a [`color`] bitmask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ColorMask(pub u8);

impl<'de> Deserialize<'de> for ColorMask {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ColorMask;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an array of color letters")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<ColorMask, A::Error> {
                let mut mask = 0;
                while let Some(Letter(bit)) = seq.next_element()? {
                    mask |= bit;
                }
                Ok(ColorMask(mask))
            }
        }
        d.deserialize_seq(V)
    }
}

/// Scryfall's `produced_mana` (`["G", "C"]`) as a [`color`] bitmask plus
/// [`color::C`] for colorless. Unknown symbols are ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ManaMask(pub u8);

impl<'de> Deserialize<'de> for ManaMask {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ManaMask;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an array of mana symbols")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<ManaMask, A::Error> {
                let mut mask = 0;
                while let Some(Letter(bit)) = seq.next_element()? {
                    mask |= bit;
                }
                Ok(ManaMask(mask))
            }
        }
        d.deserialize_seq(V)
    }
}

/// One color letter (or `C`, as [`color::C`]), read without allocating.
/// `C` never occurs in `colors`/`color_identity`/`color_indicator`, so
/// accepting it here is harmless for those.
struct Letter(u8);

impl<'de> Deserialize<'de> for Letter {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = Letter;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a color letter")
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<Letter, E> {
                Ok(Letter(match s {
                    "C" | "c" => color::C,
                    _ => color::from_letters([s]),
                }))
            }
        }
        d.deserialize_str(V)
    }
}

/// An array of strings, kept as its JSON text (for `cards.keywords`).
#[derive(Debug)]
pub(super) struct JsonArray(pub String);

impl<'de> Deserialize<'de> for JsonArray {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let items = Vec::<String>::deserialize(d)?;
        serde_json::to_string(&items)
            .map(JsonArray)
            .map_err(de::Error::custom)
    }
}

/// What's kept of a card's `all_parts`; every other entry (cards that go well
/// with it) is dropped right after parsing.
#[derive(Debug, Default)]
pub(super) struct RelatedCards {
    /// The pieces and the result of a meld, the card itself among them.
    meld: Vec<(String, MeldRole)>,
    /// Tokens, and what else isn't put in a deck but goes with the card: see
    /// [`is_extra`].
    pub tokens: Vec<String>,
}

impl RelatedCards {
    /// This card's role in a meld, given its id.
    pub fn role_of(&self, id: &str) -> Option<MeldRole> {
        self.meld.iter().find(|(i, _)| i == id).map(|(_, r)| *r)
    }
}

/// Whether this is the type line of a token, an emblem, a dungeon, or a marker
/// such as The Monarch (which is only a `Card`).
pub(super) fn is_extra(type_line: &str) -> bool {
    matches!(
        type_line.split_whitespace().next(),
        Some("Token" | "Emblem" | "Dungeon" | "Card")
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MeldRole {
    Part,
    Result,
}

impl MeldRole {
    pub fn as_str(self) -> &'static str {
        match self {
            MeldRole::Part => "meld_part",
            MeldRole::Result => "meld_result",
        }
    }
}

impl<'de> Deserialize<'de> for RelatedCards {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Part {
            #[serde(default)]
            id: String,
            #[serde(default)]
            component: Component,
            #[serde(default)]
            name: String,
            #[serde(default)]
            type_line: String,
        }
        #[derive(Default)]
        enum Component {
            Meld(MeldRole),
            Token,
            #[default]
            Other,
        }
        impl<'de> Deserialize<'de> for Component {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl Visitor<'_> for V {
                    type Value = Component;
                    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                        f.write_str("a related-card component")
                    }
                    fn visit_str<E: de::Error>(self, s: &str) -> Result<Component, E> {
                        Ok(match s {
                            "meld_part" => Component::Meld(MeldRole::Part),
                            "meld_result" => Component::Meld(MeldRole::Result),
                            "token" => Component::Token,
                            _ => Component::Other,
                        })
                    }
                }
                d.deserialize_str(V)
            }
        }
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = RelatedCards;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an array of related cards")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<RelatedCards, A::Error> {
                let mut out = RelatedCards::default();
                while let Some(p) = seq.next_element::<Part>()? {
                    match p.component {
                        Component::Meld(role) => out.meld.push((p.id, role)),
                        Component::Token => out.tokens.push(p.id),
                        // A checklist stands in for the card itself, for
                        // playing it without sleeves.
                        Component::Other
                            if is_extra(&p.type_line) && !p.name.contains("Checklist") =>
                        {
                            out.tokens.push(p.id);
                        }
                        Component::Other => {}
                    }
                }
                Ok(out)
            }
            fn visit_unit<E: de::Error>(self) -> Result<RelatedCards, E> {
                Ok(RelatedCards::default())
            }
        }
        d.deserialize_any(V)
    }
}

/// Scryfall's `legalities` object (`{"modern": "legal", ...}`) as the three
/// [`format`] bitmasks. `not_legal` (and any unrecognised status) sets no bit.
/// Keys that are not in [`format::ALL`] are dropped from the masks and kept
/// in `unknown` so the importer can report them. Nothing is allocated for
/// known keys.
#[derive(Debug, Default)]
pub(super) struct Legalities {
    pub legal: u32,
    pub banned: u32,
    pub restricted: u32,
    pub unknown: Vec<String>,
}

impl<'de> Deserialize<'de> for Legalities {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Legalities;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a map of format to legality")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Legalities, A::Error> {
                let mut out = Legalities::default();
                while let Some(key) = map.next_key::<FormatKey>()? {
                    let status = map.next_value::<LegalityStatus>()?;
                    let bit = match key {
                        FormatKey::Known(bit) => bit,
                        FormatKey::Unknown(name) => {
                            out.unknown.push(name);
                            continue;
                        }
                    };
                    match status {
                        LegalityStatus::Legal => out.legal |= bit,
                        LegalityStatus::Banned => out.banned |= bit,
                        LegalityStatus::Restricted => out.restricted |= bit,
                        LegalityStatus::Other => {}
                    }
                }
                Ok(out)
            }
        }
        d.deserialize_map(V)
    }
}

/// A format key: its bit if known, else the key itself.
enum FormatKey {
    Known(u32),
    Unknown(String),
}

impl<'de> Deserialize<'de> for FormatKey {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = FormatKey;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a format name")
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<FormatKey, E> {
                Ok(match format::bit(s) {
                    Some(bit) => FormatKey::Known(bit),
                    None => FormatKey::Unknown(s.to_owned()),
                })
            }
        }
        d.deserialize_str(V)
    }
}

/// A legality status, read without allocating.
enum LegalityStatus {
    Legal,
    Banned,
    Restricted,
    /// `not_legal`, or a status this importer does not know.
    Other,
}

impl<'de> Deserialize<'de> for LegalityStatus {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = LegalityStatus;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a legality status")
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<LegalityStatus, E> {
                Ok(match s {
                    "legal" => LegalityStatus::Legal,
                    "banned" => LegalityStatus::Banned,
                    "restricted" => LegalityStatus::Restricted,
                    _ => LegalityStatus::Other,
                })
            }
        }
        d.deserialize_str(V)
    }
}

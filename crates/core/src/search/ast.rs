//! Parsed form of a search query. Values are already validated and normalized
//! (lowercased where the match is case-insensitive), so compiling to SQL can't fail.

/// A boolean combination of filters.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
    Filter(Filter),
}

/// Comparison operator as written. `:` keeps its own variant because its meaning
/// depends on the key (`c:` is `>=`, `id:` is `<=`, numbers treat it as `=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Colon,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Op {
    pub fn as_str(self) -> &'static str {
        match self {
            Op::Colon => ":",
            Op::Eq => "=",
            Op::Ne => "!=",
            Op::Lt => "<",
            Op::Le => "<=",
            Op::Gt => ">",
            Op::Ge => ">=",
        }
    }
}

/// Substring-matched text fields (case-insensitive).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextField {
    Type,
    /// `o:` — Oracle text without reminder text (`cards.oracle_text_plain`).
    /// `~` in the value stands for the card's (or face's) name.
    Oracle,
    /// `fo:` — full Oracle text including reminder text. `~` as for `Oracle`.
    FullOracle,
    /// `ft:` / `flavor:`.
    Flavor,
    Artist,
}

/// Fields that `name:`, `t:`, `o:`, `fo:`, `ft:` accept a `/regex/` for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegexField {
    Name,
    Type,
    Oracle,
    FullOracle,
    Flavor,
}

/// Numeric card properties, compared with a number or with each other
/// (`pow>tou`). Missing values (no power, no price, no rank) never match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumField {
    Cmc,
    Power,
    Toughness,
    /// `pt` / `powtou`: power + toughness.
    PowTou,
    Loyalty,
    Defense,
    Usd,
    Eur,
    Tix,
    /// `edhrec` / `edhrecrank`.
    EdhrecRank,
    /// `artists`: number of artists on the printing.
    Artists,
    /// `illustrations`: distinct illustrations of the Oracle card.
    Illustrations,
    /// `prints`, `paperprints`, `sets`, `papersets`: counts over the Oracle card.
    Prints,
    PaperPrints,
    Sets,
    PaperSets,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorField {
    /// `c:` — `:` means "at least these colors".
    Colors,
    /// `id:` — `:` means "fits in this identity".
    Identity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorValue {
    /// Bitmask per [`crate::model::color`]; `0` is colorless.
    Mask(u8),
    /// Two or more colors.
    Multicolor,
    /// `c=2`, `id<=1`: compare the number of colors.
    Count(u8),
}

/// Right-hand side of a numeric comparison.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NumValue {
    Number(f64),
    /// `pow>tou`: another field of the same card.
    Field(NumField),
}

/// A mana cost or symbol multiset as written in a query (`m:2WW`,
/// `m:{R/P}`, `devotion:{u/b}{u/b}`), parsed by [`crate::mana`].
pub type ManaQuery = crate::mana::ManaCost;

/// `date:` / `year:` values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DateValue {
    /// `YYYY-MM-DD`.
    Date(String),
    /// A lowercase set code standing for that set's release date.
    Set(String),
    /// `now` / `today`, resolved when the query runs.
    Today,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Game {
    Paper,
    Mtgo,
    Arena,
}

impl Game {
    /// Value in `cards.games`.
    pub fn as_str(self) -> &'static str {
        match self {
            Game::Paper => "paper",
            Game::Mtgo => "mtgo",
            Game::Arena => "arena",
        }
    }
}

/// `in:` — some printing of the same Oracle card has this property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InValue {
    /// Lowercase set code.
    Set(String),
    Rarity(Rarity),
    /// Lowercase language code.
    Lang(String),
    Game(Game),
    /// Scryfall `set_type` value, e.g. `core`, `draft_innovation`.
    SetType(String),
    /// `in:booster`: some printing was available in boosters.
    Booster,
}

/// `new:` — this printing is the first of its Oracle card with a new …
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewField {
    Rarity,
    Art,
    Artist,
    Flavor,
    Frame,
    Language,
}

/// `frame:` values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameValue {
    /// `1993`, `1997`, `2003`, `2015`, `future` (`cards.frame`).
    Edition(String),
    /// A frame effect (`legendary`, `showcase`, …) in `cards.frame_effects`.
    Effect(String),
}

/// `lang:` values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LangValue {
    /// Lowercase Scryfall language code (`ja`, `zhs`, …); names like
    /// `japanese` are mapped by the parser.
    Code(String),
    /// `lang:any`: every language, not only the default printings.
    Any,
}

/// `has:` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HasFlag {
    Indicator,
    Watermark,
}

/// Named land cycles (`is:fetchland`, …). Aliases are resolved by the parser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LandCycle {
    /// bikeland, cycleland, bicycleland
    Bikeland,
    /// bondland, crowdland, bbdland, battlebondland
    Bondland,
    /// bounceland, karoo
    Bounceland,
    /// canopyland, canland
    Canopyland,
    Checkland,
    Dual,
    Fastland,
    Fetchland,
    Filterland,
    Gainland,
    Painland,
    Pathway,
    Scryland,
    Surveilland,
    /// shadowland, snarl
    Shadowland,
    Shockland,
    Slowland,
    Storageland,
    /// tangoland, battleland
    Tangoland,
    /// tricycleland, trikeland, triome
    Triome,
    Triland,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rarity {
    Common,
    Uncommon,
    Rare,
    Mythic,
    Special,
    Bonus,
}

impl Rarity {
    /// Value stored in `cards.rarity`.
    pub fn as_str(self) -> &'static str {
        match self {
            Rarity::Common => "common",
            Rarity::Uncommon => "uncommon",
            Rarity::Rare => "rare",
            Rarity::Mythic => "mythic",
            Rarity::Special => "special",
            Rarity::Bonus => "bonus",
        }
    }

    /// Position in common < uncommon < rare < mythic; `None` for special/bonus.
    pub fn rank(self) -> Option<i64> {
        match self {
            Rarity::Common => Some(0),
            Rarity::Uncommon => Some(1),
            Rarity::Rare => Some(2),
            Rarity::Mythic => Some(3),
            Rarity::Special | Rarity::Bonus => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Legality {
    /// `f:` — legal or restricted.
    Legal,
    Banned,
    Restricted,
}

/// `is:` / `not:` values. Aliases are resolved by the parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IsFlag {
    // Multi-faced.
    /// Double-faced: transform, modal DFC, meld (and DFC tokens with include:extras).
    Dfc,
    Mdfc,
    /// transform, tdfc
    Transform,
    Meld,
    MeldPart,
    MeldResult,
    Split,
    Flip,
    Adventure,
    Leveler,

    // Spells, permanents, effects.
    Spell,
    Permanent,
    Historic,
    Party,
    Outlaw,
    Modal,
    /// Creature with no rules text.
    Vanilla,
    /// Creature whose rules text is only keyword abilities.
    FrenchVanilla,
    /// 2-mana-value 2/2 creature.
    Bear,
    /// manland, creatureland: lands that can become creatures.
    Manland,
    Hybrid,
    Phyrexian,
    Funny,

    // Formats and commanders.
    /// Legendary creature/background (front face) or "can be your commander".
    Commander,
    Brawler,
    Companion,
    DuelCommander,
    Oathbreaker,
    Partner,
    GameChanger,
    Reserved,

    // Printing: frame, finish, image.
    /// is:full, is:fullart
    FullArt,
    Foil,
    NonFoil,
    Etched,
    Glossy,
    Hires,
    UniversesBeyond,
    /// Default Magic frame / atypical frame treatment.
    Default,
    Atypical,
    /// 2015 frame (`is:new`) / 1993 or 1997 frame (`is:old`).
    NewFrame,
    OldFrame,
    Masterpiece,
    /// A frame effect by its Scryfall name (`is:showcase`, `is:colorshifted`,
    /// `is:extendedart`, …).
    FrameEffect(String),

    // Games, promos, sales.
    Digital,
    Alchemy,
    Promo,
    Spotlight,
    ScryfallPreview,
    Booster,
    /// A Scryfall promo type, underscores removed (`is:judge_gift` →
    /// `judgegift`, `is:planeswalker_deck` → `planeswalkerdeck`).
    PromoType(String),

    // Reprints.
    Reprint,
    /// Printed in only one set.
    Unique,

    Land(LandCycle),
}

/// `unique:` modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unique {
    Cards,
    /// `unique:prints`, also `++`.
    Prints,
    /// `unique:art`, also `@@`.
    Art,
}

/// `order:` keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderKey {
    Artist,
    Cmc,
    Power,
    Toughness,
    Set,
    Name,
    Usd,
    Tix,
    Eur,
    Rarity,
    Color,
    Released,
    Spoiled,
    Edhrec,
    Penny,
    Review,
    ImageUpdated,
}

impl OrderKey {
    /// The keyword's value in a query (`order:<value>`).
    pub fn as_str(self) -> &'static str {
        match self {
            OrderKey::Artist => "artist",
            OrderKey::Cmc => "cmc",
            OrderKey::Power => "power",
            OrderKey::Toughness => "toughness",
            OrderKey::Set => "set",
            OrderKey::Name => "name",
            OrderKey::Usd => "usd",
            OrderKey::Tix => "tix",
            OrderKey::Eur => "eur",
            OrderKey::Rarity => "rarity",
            OrderKey::Color => "color",
            OrderKey::Released => "released",
            OrderKey::Spoiled => "spoiled",
            OrderKey::Edhrec => "edhrec",
            OrderKey::Penny => "penny",
            OrderKey::Review => "review",
            OrderKey::ImageUpdated => "imageupdated",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Asc,
    Desc,
}

pub use crate::model::Currency;

/// `prefer:` — which printing represents each card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prefer {
    Oldest,
    Newest,
    /// `usd-low`, `eur-high`, …
    PriceLow(Currency),
    PriceHigh(Currency),
    Promo,
    Default,
    Atypical,
    /// `universesbeyond` / `ub`
    UniversesBeyond,
    /// `notuniversesbeyond` / `notub`
    NotUniversesBeyond,
}

/// `display:` — only a hint for the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayMode {
    Grid,
    Checklist,
    Full,
    Text,
}

/// Display keywords. Like `include:extras` they are query-wide settings, not
/// row conditions: lifted out of the tree wherever they appear. If one is
/// given twice, the last wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryOption {
    Unique(Unique),
    Order(OrderKey),
    Direction(Direction),
    Prefer(Prefer),
    Display(DisplayMode),
    /// `cheapest:usd`: per card, only its cheapest printing with that price.
    Cheapest(Currency),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Filter {
    /// Bare word / quoted phrase: name contains. The value is
    /// [`crate::model::text::fold`]ed, to match `name_folded`.
    Name(String),
    /// `!name`: exact name, full or any face. Folded like [`Filter::Name`].
    ExactName(String),
    Text {
        field: TextField,
        value: String,
    },
    /// Exact keyword ability, case-insensitive.
    Keyword(String),
    Color {
        field: ColorField,
        op: Op,
        value: ColorValue,
    },
    Number {
        field: NumField,
        op: Op,
        value: f64,
    },
    /// `pow>tou`: compare two fields of the same card.
    CompareFields {
        left: NumField,
        op: Op,
        right: NumField,
    },
    /// `mv:even` (`true`) / `mv:odd` (`false`).
    ManaValueEven(bool),
    /// `/regex/` on a text field. `pattern` is as written between the slashes
    /// with `\/` unescaped to `/`; Scryfall's extensions (`~`, `\sm`, `\spt`, …)
    /// are expanded when it is compiled. Already validated by the parser.
    Regex {
        field: RegexField,
        pattern: String,
    },
    /// `m:` / `mana:` with Scryfall's subset/superset comparison.
    Mana {
        op: Op,
        cost: ManaQuery,
    },
    /// `devotion:` — permanents whose cost contributes at least (`:`/`>=`) or
    /// exactly this much devotion.
    Devotion {
        op: Op,
        cost: ManaQuery,
    },
    /// `produces:` — color bitmask including [`crate::model::color::C`];
    /// `:` means "produces at least these".
    Produces {
        op: Op,
        value: ColorValue,
    },
    /// Release year of the printing.
    Year {
        op: Op,
        value: i32,
    },
    /// `date:` release date of the printing.
    Date {
        op: Op,
        value: DateValue,
    },
    Rarity {
        op: Op,
        value: Rarity,
    },
    /// Lowercase set code.
    Set(String),
    /// `b:` / `block:` — any set code of the block; lowercase.
    Block(String),
    /// `g:` / `group:` — sets tied to this set (parent, siblings, children); lowercase.
    Group(String),
    /// `st:` — Scryfall `set_type`, e.g. `draft_innovation`.
    SetType(String),
    In(InValue),
    New(NewField),
    Border(String),
    Frame(FrameValue),
    /// `stamp:` security stamp, lowercase.
    Stamp(String),
    /// `wm:` watermark, lowercase, exact.
    Watermark(String),
    Game(Game),
    Has(HasFlag),
    CollectorNumber {
        op: Op,
        value: String,
    },
    Lang(LangValue),
    /// `format` is the format's bit from [`crate::model::format::bit`].
    Format {
        legality: Legality,
        format: u32,
    },
    Is(IsFlag),
    /// `include:extras`: a query-wide flag, not a row condition. It is lifted out
    /// of the tree wherever it appears (even under `or`/`-`).
    IncludeExtras,
    /// Display keywords; lifted out like `IncludeExtras`.
    Option(QueryOption),
}

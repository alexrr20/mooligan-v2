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

/// Substring-matched text fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextField {
    Type,
    /// `~` in the value stands for the card's (or face's) name.
    Oracle,
    Artist,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumField {
    Cmc,
    Power,
    Toughness,
    Loyalty,
    Defense,
    Usd,
    Eur,
    Tix,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsFlag {
    /// Double-faced: transform, modal DFC, meld (and DFC tokens with include:extras).
    Dfc,
    Mdfc,
    Transform,
    Meld,
    Split,
    Flip,
    Adventure,
    /// Legendary creature/background (front face) or "can be your commander".
    Commander,
    Digital,
    Permanent,
    /// Creature with no rules text.
    Vanilla,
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
    /// Release year of the printing.
    Year {
        op: Op,
        value: i32,
    },
    Rarity {
        op: Op,
        value: Rarity,
    },
    /// Lowercase set code.
    Set(String),
    CollectorNumber {
        op: Op,
        value: String,
    },
    /// Lowercase language code.
    Lang(String),
    /// `format` is the format's bit from [`crate::model::format::bit`].
    Format {
        legality: Legality,
        format: u32,
    },
    Is(IsFlag),
    /// `include:extras`: a query-wide flag, not a row condition. It is lifted out
    /// of the tree wherever it appears (even under `or`/`-`).
    IncludeExtras,
}

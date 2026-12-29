//! [`Expr`] → SQL `WHERE` fragment over `cards`, with bound parameters, plus
//! the query-wide [`Settings`] (display keywords, `include:extras`, which
//! default-hidden cards the query reveals) and the SQL pieces `search` needs
//! for them (visibility, preferred printing, sort keys).
//!
//! Rules:
//! - User input only ever reaches SQL as a bound parameter (`?N`). Literals in
//!   the generated SQL are fixed strings from this file.
//! - Every leaf evaluates to 0 or 1, never NULL (nullable columns are wrapped in
//!   `CASE WHEN … THEN 1 ELSE 0 END`), so `-term` is the exact complement of
//!   `term`. Not `coalesce(a AND b, 0)`: inside a function argument SQLite
//!   evaluates both sides of AND, which made `o:"~ …"` 2x slower.
//! - Multi-faced cards: text fields hold every face (joined), so substring
//!   tests see all faces. Colors, power/toughness and mana costs are tested
//!   per face where Scryfall does (any face may match).
//!
//! Semantics were checked against Scryfall's API; the notes on each piece
//! say what was verified.

use rusqlite::types::Value;

use super::ast::*;
use super::functions::OP_CODES;
use crate::model::color;

pub(crate) struct Compiled {
    /// `None` when the query has no row conditions (e.g. only `include:extras`).
    pub sql: Option<String>,
    pub params: Vec<Value>,
    pub settings: Settings,
}

/// Query-wide settings, lifted out of the tree wherever they appear (even
/// under `or` / `-`). For display keywords given twice, the last one wins.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Settings {
    /// `include:extras`.
    pub include_extras: bool,
    /// Show every hidden kind of card: `include:extras`, any set term
    /// (`e:tm19` shows that set's tokens, `-e:lea` still reveals), `is:dfc`.
    pub reveal_all: bool,
    /// `t:token`, `t:plane`, … reveal those layouts.
    pub reveal_tokens: bool,
    pub reveal_emblems: bool,
    pub reveal_planes: bool,
    pub reveal_schemes: bool,
    pub reveal_vanguards: bool,
    /// `is:funny` / `not:funny` reveal the funny cards hidden by default
    /// (playtest and holiday cards).
    pub reveal_funny: bool,
    /// A `lang:` term: non-default printings (other languages) are searched.
    pub any_lang: bool,
    pub unique: Option<Unique>,
    pub order: Option<OrderKey>,
    pub direction: Option<Direction>,
    pub prefer: Option<Prefer>,
    pub display: Option<DisplayMode>,
    pub cheapest: Option<Currency>,
}

pub(crate) fn compile(expr: &Expr) -> Compiled {
    let mut settings = Settings::default();
    collect_settings(expr, &mut settings);
    let mut c = Compiler { params: Vec::new() };
    let sql = c.expr(expr);
    Compiled {
        sql,
        params: c.params,
        settings,
    }
}

/// Walk the tree in source order collecting [`Settings`].
fn collect_settings(e: &Expr, s: &mut Settings) {
    match e {
        Expr::And(xs) | Expr::Or(xs) => xs.iter().for_each(|x| collect_settings(x, s)),
        Expr::Not(x) => collect_settings(x, s),
        Expr::Filter(f) => match f {
            Filter::IncludeExtras => {
                s.include_extras = true;
                s.reveal_all = true;
            }
            // Verified: `e:tm19` lists tokens, `a:proce` and `wm:orzhov`
            // list tokens, `name:/\bizzet\b/` lists an emblem, a plane and
            // playtest cards, `b:`/`g:` counts include the sets' tokens.
            Filter::Set(_)
            | Filter::Block(_)
            | Filter::Group(_)
            | Filter::Is(IsFlag::Dfc)
            | Filter::Watermark(_)
            | Filter::Has(HasFlag::Watermark)
            | Filter::Text {
                field: TextField::Artist,
                ..
            }
            | Filter::Regex {
                field: RegexField::Name,
                ..
            } => s.reveal_all = true,
            Filter::Is(IsFlag::Funny) => s.reveal_funny = true,
            Filter::Lang(_) => s.any_lang = true,
            Filter::Text {
                field: TextField::Type,
                value,
            } => {
                for word in value.split_whitespace() {
                    match word {
                        "token" => s.reveal_tokens = true,
                        "emblem" => s.reveal_emblems = true,
                        "plane" | "phenomenon" => s.reveal_planes = true,
                        "scheme" => s.reveal_schemes = true,
                        "vanguard" => s.reveal_vanguards = true,
                        _ => {}
                    }
                }
            }
            Filter::Option(o) => match *o {
                QueryOption::Unique(u) => s.unique = Some(u),
                QueryOption::Order(k) => s.order = Some(k),
                QueryOption::Direction(d) => s.direction = Some(d),
                QueryOption::Prefer(p) => s.prefer = Some(p),
                QueryOption::Display(d) => s.display = Some(d),
                QueryOption::Cheapest(c) => s.cheapest = Some(c),
            },
            _ => {}
        },
    }
}

struct Compiler {
    params: Vec<Value>,
}

/// Single-row `NOT NULL`-safe test that a TEXT stat (power, toughness, loyalty, defense)
/// is a plain number such as `3`, `-1` or `.5`, i.e. not `*`, `1+*` or `X`.
fn numeric_text(col: &str) -> String {
    format!("(trim({col}, '0123456789.-') = '' AND {col} GLOB '*[0-9]*')")
}

/// SQL that escapes `col` for use inside a LIKE pattern with `ESCAPE '\'`.
#[cfg(test)]
fn like_escaped(col: &str) -> String {
    format!(r"replace(replace(replace({col}, '\', '\\'), '%', '\%'), '_', '\_')")
}

fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn contains_pattern(s: &str) -> String {
    format!("%{}%", escape_like(s))
}

fn cmp_sql(op: Op) -> &'static str {
    match op {
        Op::Colon | Op::Eq => "=",
        Op::Ne => "!=",
        Op::Lt => "<",
        Op::Le => "<=",
        Op::Gt => ">",
        Op::Ge => ">=",
    }
}

/// Code of `op` in [`OP_CODES`] for the SQL functions; `:` is `>=`.
fn op_code(op: Op) -> i64 {
    let s = match op {
        Op::Colon => ">=",
        op => cmp_sql(op),
    };
    OP_CODES.iter().position(|o| *o == s).unwrap_or(5) as i64
}

/// `CASE WHEN cond THEN 1 ELSE 0 END`: 0/1 even when `cond` is NULL.
fn nz(cond: &str) -> String {
    format!("(CASE WHEN {cond} THEN 1 ELSE 0 END)")
}

/// Quote a fixed string from this file as an SQL literal.
#[cfg(test)]
fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Front face of a combined `type_line` ("A // B" → "A").
const FRONT_TYPE: &str = "substr(cards.type_line, 1, instr(cards.type_line || ' // ', ' // ') - 1)";
/// Back face of a combined `type_line` (empty for one-faced cards).
const BACK_TYPE: &str = "(CASE WHEN instr(cards.type_line, ' // ') > 0 THEN substr(cards.type_line, instr(cards.type_line, ' // ') + 4) ELSE '' END)";
/// Front face's mana cost.
const FRONT_COST: &str = "substr(cards.mana_cost, 1, instr(cards.mana_cost || ' // ', ' // ') - 1)";

/// Layouts whose faces have their own colors (Scryfall gives these cards no
/// top-level colors). Color terms match if any face matches: `shaile c=wb`
/// finds nothing on Scryfall (faces W and B), `emeria's call c=w t:land`
/// finds the card (W front, Land back).
const FACE_COLOR_LAYOUTS: &str =
    "('transform', 'modal_dfc', 'double_faced_token', 'reversible_card', 'art_series')";

/// Layouts hidden by default, each revealed by `include:extras`, a set term,
/// or a type term naming it.
const TOKEN_LAYOUTS: &str = "'token', 'double_faced_token'";

/// A funny printing (`is:funny`): legal in no format and from a funny set,
/// silver-bordered, acorn/heart-stamped or a playtest card. Verified:
/// Scryfall's `is:funny mv=3` (286 cards) is exactly this; legal Unfinity
/// cards ("Saw in Half") and banned ones ("Ticketomaton") are not funny.
const FUNNY: &str = "(CASE WHEN (cards.legal_formats | cards.banned_formats | cards.restricted_formats) = 0 \
    AND (cards.set_type = 'funny' OR cards.border_color = 'silver' \
    OR cards.security_stamp IN ('acorn', 'heart') OR cards.promo_types LIKE '%\"playtest\"%') \
    THEN 1 ELSE 0 END)";

/// Printings in Scryfall's "atypical" frame treatments (`is:atypical`);
/// `is:default` is the exact complement (Scryfall: `is:default is:atypical`
/// matches nothing). Showcase, extended art, inverted, shattered glass,
/// borderless, full art, booster-fun, Future Sight frame, and foil-only
/// printings with a date stamp or special foil (prerelease promos, `★`
/// surge foils). ~1% off Scryfall's counts.
const ATYPICAL: &str = "(CASE WHEN cards.border_color = 'borderless' OR cards.full_art != 0 \
    OR cards.frame = 'future' \
    OR (cards.frame_effects != '[]' AND (cards.frame_effects LIKE '%\"showcase\"%' \
        OR cards.frame_effects LIKE '%\"extendedart\"%' OR cards.frame_effects LIKE '%\"inverted\"%' \
        OR cards.frame_effects LIKE '%\"shatteredglass\"%')) \
    OR (cards.promo_types != '[]' AND (cards.promo_types LIKE '%\"boosterfun\"%' \
        OR (cards.finishes NOT LIKE '%\"nonfoil\"%' AND (cards.promo_types LIKE '%\"datestamped\"%' \
            OR cards.promo_types LIKE '%\"prerelease\"%' OR cards.promo_types LIKE '%\"surgefoil\"%' \
            OR cards.promo_types LIKE '%\"serialized\"%')))) \
    THEN 1 ELSE 0 END)";

/// Visible-by-default condition for `settings`, or `None` if everything is
/// visible. Verified against Scryfall's counts (`mv=3`: 8210 vs 8434 with
/// `include:extras`; `mv=0`: 1460):
/// - tokens, emblems, art series, planes/phenomena, schemes, vanguards,
///   cards typed `Card` (checklists, Jumpstart front cards, substitute
///   cards) and `Token …` cards are hidden; `t:token`, `t:emblem`,
///   `t:plane`, `t:phenomenon`, `t:scheme`, `t:vanguard` reveal theirs (whole
///   words only: `t:pla` and `t:planeswalker` don't reveal planes);
/// - "memorabilia" sets (World Championship decks, Collectors' Edition, …);
/// - playtest cards and holiday cards (Happy Holidays, Heroes of the Realm,
///   HasCon) — revealed by `is:funny`, which reveals funny non-tokens;
/// - digital printings legal nowhere (Alchemy "specialize" variants);
/// - with no `lang:` term, non-default printings (other languages).
///
/// `include:extras`, any `s:`/`e:` term (even negated: `robot chicken -e:lea`
/// finds the memorabilia card) and `is:dfc` reveal everything but other
/// languages.
pub(crate) fn visibility(s: &Settings) -> Option<String> {
    let mut parts = Vec::new();
    if !s.any_lang {
        parts.push("cards.is_default = 1".to_string());
    }
    if !s.reveal_all {
        let mut layouts = vec!["'art_series'"];
        // Layouts a type term asked for are shown whatever else would hide
        // them: Scryfall's `t:plane` (226) includes playtest planes.
        let mut revealed = Vec::new();
        if s.reveal_tokens {
            revealed.push(TOKEN_LAYOUTS);
        } else {
            layouts.push(TOKEN_LAYOUTS);
        }
        for (r, layout) in [
            (s.reveal_emblems, "'emblem'"),
            (s.reveal_planes, "'planar'"),
            (s.reveal_schemes, "'scheme'"),
            (s.reveal_vanguards, "'vanguard'"),
        ] {
            if r {
                revealed.push(layout);
            } else {
                layouts.push(layout);
            }
        }
        let mut hidden = vec![
            format!("cards.layout IN ({})", layouts.join(", ")),
            "cards.set_type = 'memorabilia'".to_string(),
            "cards.type_line = 'Card'".to_string(),
            "cards.type_line LIKE 'Card %'".to_string(),
            "(cards.set_type = 'funny' AND (cards.set_code IN ('hho', 'h17', 'phtr') \
             OR cards.set_code GLOB 'ph[0-9][0-9]'))"
                .to_string(),
            "(cards.digital != 0 AND (cards.legal_formats | cards.banned_formats | cards.restricted_formats) = 0)"
                .to_string(),
            "(cards.promo_types != '[]' AND cards.promo_types LIKE '%\"playtest\"%')".to_string(),
            // Arena-only reprints numbered 900+ in Alchemy sets (Scryfall's
            // `!"nadir kraken" unique:prints` leaves out hbg #906).
            "(cards.set_type = 'alchemy' AND CAST(cards.collector_number AS INTEGER) >= 900)"
                .to_string(),
        ];
        if !s.reveal_tokens {
            // "Token" in the supertypes / types, before the first " —".
            hidden.push(
                "instr(cards.type_line, 'Token') BETWEEN 1 AND instr(cards.type_line || ' —', ' —')"
                    .to_string(),
            );
        }
        let mut visible = format!("NOT ({})", hidden.join(" OR "));
        if s.reveal_funny {
            visible = format!("({visible} OR ({FUNNY} AND cards.layout NOT IN ({TOKEN_LAYOUTS})))");
        }
        if !revealed.is_empty() {
            visible = format!("({visible} OR cards.layout IN ({}))", revealed.join(", "));
        }
        parts.push(visible);
    }
    (!parts.is_empty()).then(|| parts.join(" AND "))
}

/// Default preference among printings of one card, highest first: not an
/// atypical frame, not a promo, an all-digit collector number (no `★`,
/// `s`, `p` variants, no The List `DOM-190`), paper, not a box set (Secret
/// Lair, Game Night), nonfoil available, a modern frame — then the newest.
/// Reverse-engineered from Scryfall's `oracle_cards` bulk file (its pick per
/// card is what unique:cards shows): this agrees on 92.5% of cards. The
/// rest depends on data the catalog doesn't have.
///
/// A number, larger is better: score × 10⁸ + `YYYYMMDD`.
fn default_preference(any_lang: bool) -> String {
    let lang = if any_lang {
        "(cards.is_default != 0) * 256 + (cards.lang = 'en') * 128 + "
    } else {
        ""
    };
    format!(
        "(({lang}(1 - {ATYPICAL}) * 64 + (cards.promo = 0) * 32 \
         + (cards.collector_number NOT GLOB '*[^0-9]*') * 16 + (cards.digital = 0) * 8 \
         + (cards.set_type != 'box') * 4 + (cards.finishes LIKE '%\"nonfoil\"%') * 2 \
         + (cards.frame IN ('2003', '2015'))) * 100000000 \
         + CAST(replace(cards.released_at, '-', '') AS INTEGER))"
    )
}

fn price_col(c: Currency) -> &'static str {
    match c {
        Currency::Usd => "cards.usd",
        Currency::Eur => "cards.eur",
        Currency::Tix => "cards.tix",
    }
}

/// SQL number ranking printings of one card for `prefer:` (or `cheapest:`),
/// larger is better.
pub(crate) fn preference(s: &Settings) -> String {
    let base = default_preference(s.any_lang);
    let date = "CAST(replace(cards.released_at, '-', '') AS INTEGER)";
    if let Some(c) = s.cheapest {
        return format!("(coalesce(-{} * 100, -1e9) * 1e11 + {base})", price_col(c));
    }
    match s.prefer {
        None => base,
        Some(Prefer::Oldest) => format!("((99999999 - {date}) * 1e11 + {base})"),
        Some(Prefer::Newest) => format!("({date} * 1e11 + {base})"),
        Some(Prefer::PriceLow(c)) => {
            format!("(coalesce(-{} * 100, -1e9) * 1e11 + {base})", price_col(c))
        }
        Some(Prefer::PriceHigh(c)) => {
            format!("(coalesce({} * 100, -1e9) * 1e11 + {base})", price_col(c))
        }
        Some(Prefer::Promo) => format!("((cards.promo != 0) * 1e12 + {base})"),
        Some(Prefer::Default) => format!("((1 - {ATYPICAL}) * 1e12 + {base})"),
        Some(Prefer::Atypical) => format!("({ATYPICAL} * 1e12 + {base})"),
        Some(Prefer::UniversesBeyond) => {
            format!("((cards.promo_types LIKE '%\"universesbeyond\"%') * 1e12 + {base})")
        }
        Some(Prefer::NotUniversesBeyond) => {
            format!("((cards.promo_types NOT LIKE '%\"universesbeyond\"%') * 1e12 + {base})")
        }
    }
}

/// Rank of a color mask in Scryfall's `order:color`: white, blue, black,
/// red, green, then guilds (Azorius, Dimir, Rakdos, Gruul, Selesnya, Orzhov,
/// Izzet, Golgari, Boros, Simic), shards, wedges, four colors, five colors,
/// colorless last. (Verified on legendary goblins: R, then BR, GR, UR, then
/// UBR, BRG.)
fn color_rank(col: &str) -> String {
    use color::{B, G, R, U, W};
    let order: [u8; 32] = [
        W,
        U,
        B,
        R,
        G,
        W | U,
        U | B,
        B | R,
        R | G,
        G | W,
        W | B,
        U | R,
        B | G,
        R | W,
        G | U,
        G | W | U,
        W | U | B,
        U | B | R,
        B | R | G,
        R | G | W,
        W | B | G,
        U | R | W,
        B | G | U,
        R | W | B,
        G | U | R,
        W | U | B | R,
        U | B | R | G,
        B | R | G | W,
        R | G | W | U,
        G | W | U | B,
        W | U | B | R | G,
        0,
    ];
    let arms: String = order
        .iter()
        .enumerate()
        .map(|(i, m)| format!(" WHEN {m} THEN {i}"))
        .collect();
    format!("(CASE {col}{arms} ELSE 32 END)")
}

const RARITY_RANK: &str = "(CASE cards.rarity WHEN 'common' THEN 0 WHEN 'uncommon' THEN 1 \
    WHEN 'rare' THEN 2 WHEN 'mythic' THEN 3 WHEN 'special' THEN 4 WHEN 'bonus' THEN 5 END)";

/// Sort keys (SQL expression over `cards`, descending?) for `order:`, with
/// Scryfall's default direction per key. Verified on `t:legendary
/// t:goblin`: cmc, power, toughness, artist, edhrec, penny, color and name
/// ascend; usd/eur/tix, rarity and released descend; set sorts by code
/// then collector number; released ties sort by set code then collector
/// number, in the same direction. Ties then sort by name. Missing values
/// always sort last.
pub(crate) fn order_keys(s: &Settings) -> Vec<(String, bool)> {
    let num = |col: &str| {
        format!(
            "(CASE WHEN cards.{col} IS NULL THEN NULL WHEN {} THEN CAST(cards.{col} AS REAL) ELSE -1000 END)",
            numeric_text(&format!("cards.{col}"))
        )
    };
    let cn = "CAST(cards.collector_number AS INTEGER)".to_string();
    let (keys, desc): (Vec<String>, bool) = match s.order.unwrap_or(OrderKey::Name) {
        OrderKey::Name => (vec!["cards.name_folded".into()], false),
        OrderKey::Cmc => (vec!["cards.cmc".into()], false),
        OrderKey::Power => (vec![num("power")], false),
        OrderKey::Toughness => (vec![num("toughness")], false),
        OrderKey::Set => (
            vec!["cards.set_code".into(), cn, "cards.collector_number".into()],
            false,
        ),
        OrderKey::Usd => (vec!["cards.usd".into()], true),
        OrderKey::Eur => (vec!["cards.eur".into()], true),
        OrderKey::Tix => (vec!["cards.tix".into()], true),
        OrderKey::Rarity => (vec![RARITY_RANK.into()], true),
        OrderKey::Color => (vec![color_rank("cards.colors")], false),
        OrderKey::Released => (
            vec![
                "cards.released_at".into(),
                "cards.set_code".into(),
                cn,
                "cards.collector_number".into(),
            ],
            true,
        ),
        OrderKey::Spoiled => (
            vec!["coalesce(cards.previewed_at, cards.released_at)".into()],
            true,
        ),
        OrderKey::Edhrec => (vec!["cards.edhrec_rank".into()], false),
        OrderKey::Penny => (vec!["cards.penny_rank".into()], false),
        // A set review's order: by color, then mana value.
        OrderKey::Review => (vec![color_rank("cards.colors"), "cards.cmc".into()], false),
        OrderKey::ImageUpdated => (vec!["cards.image_updated_at".into()], true),
        OrderKey::Artist => (vec!["cards.artist COLLATE NOCASE".into()], false),
    };
    let desc = match s.direction {
        Some(Direction::Asc) => false,
        Some(Direction::Desc) => true,
        None => desc,
    };
    keys.into_iter().map(|k| (k, desc)).collect()
}

/// Land cycles, as Scryfall lists them (each `is:` value is a fixed list of
/// names there; these are copied from its results).
const LAND_CYCLES: &[(LandCycle, &str)] = &[
    (
        LandCycle::Bikeland,
        "'Canyon Slough', 'Coastal Peak', 'Festering Thicket', 'Fetid Pools', 'Glittering Massif', 'Irrigated Farmland', 'Rain-Slicked Copse', 'Scattered Groves', 'Sheltered Thicket', 'Umbral Expanse'",
    ),
    (
        LandCycle::Bondland,
        "'Bountiful Promenade', 'Luxury Suite', 'Morphic Pool', 'Rejuvenating Springs', 'Sea of Clouds', 'Spectator Seating', 'Spire Garden', 'Training Center', 'Undergrowth Stadium', 'Vault of Champions'",
    ),
    (
        LandCycle::Bounceland,
        "'Arid Archway', 'Azorius Chancery', 'Boros Garrison', 'Coral Atoll', 'Dimir Aqueduct', 'Dormant Volcano', 'Everglades', 'Golgari Rot Farm', 'Gruul Turf', 'Guildless Commons', 'Izzet Boilerworks', 'Jungle Basin', 'Karoo', 'Orzhov Basilica', 'Rakdos Carnarium', 'Selesnya Sanctuary', 'Simic Growth Chamber'",
    ),
    (
        LandCycle::Canopyland,
        "'Fiery Islet', 'Horizon Canopy', 'Nurturing Peatland', 'Silent Clearing', 'Sunbaked Canyon', 'Waterlogged Grove'",
    ),
    (
        LandCycle::Checkland,
        "'Clifftop Retreat', 'Dragonskull Summit', 'Drowned Catacomb', 'Glacial Fortress', 'Hinterland Harbor', 'Isolated Chapel', 'Rootbound Crag', 'Sulfur Falls', 'Sunpetal Grove', 'Woodland Cemetery'",
    ),
    (
        LandCycle::Dual,
        "'Badlands', 'Bayou', 'Plateau', 'Savannah', 'Scrubland', 'Taiga', 'Tropical Island', 'Tundra', 'Underground Sea', 'Volcanic Island'",
    ),
    (
        LandCycle::Fastland,
        "'Blackcleave Cliffs', 'Blooming Marsh', 'Botanical Sanctum', 'Concealed Courtyard', 'Copperline Gorge', 'Darkslick Shores', 'Inspiring Vantage', 'Razorverge Thicket', 'Seachrome Coast', 'Spirebluff Canal'",
    ),
    (
        LandCycle::Fetchland,
        "'Arid Mesa', 'Bloodstained Mire', 'Flooded Strand', 'Marsh Flats', 'Misty Rainforest', 'Polluted Delta', 'Scalding Tarn', 'Verdant Catacombs', 'Windswept Heath', 'Wooded Foothills'",
    ),
    (
        LandCycle::Filterland,
        "'Cascade Bluffs', 'Cascading Cataracts', 'Crystal Quarry', 'Darkwater Catacombs', 'Desolate Mire', 'Ferrous Lake', 'Fetid Heath', 'Fire-Lit Thicket', 'Flooded Grove', 'Graven Cairns', 'Mossfire Valley', 'Mystic Gate', 'Overflowing Basin', 'Rugged Prairie', 'Shadowblood Ridge', 'Skycloud Expanse', 'Sungrass Prairie', 'Sunken Ruins', 'Sunscorched Divide', 'Twilight Mire', 'Viridescent Bog', 'Wooded Bastion'",
    ),
    (
        LandCycle::Gainland,
        "'Akoum Refuge', 'Bloodfell Caves', 'Blossoming Sands', 'Dismal Backwater', 'Graypelt Refuge', 'Jungle Hollow', 'Jwar Isle Refuge', 'Kazandu Refuge', 'Rugged Highlands', 'Scoured Barrens', 'Sejiri Refuge', 'Swiftwater Cliffs', 'Thornwood Falls', 'Tranquil Cove', 'Wind-Scarred Crag'",
    ),
    (
        LandCycle::Painland,
        "'Adarkar Wastes', 'Battlefield Forge', 'Brushland', 'Caves of Koilos', 'Karplusan Forest', 'Llanowar Wastes', 'Shivan Reef', 'Sulfurous Springs', 'Underground River', 'Yavimaya Coast'",
    ),
    (
        LandCycle::Pathway,
        "'Barkchannel Pathway // Tidechannel Pathway', 'Blightstep Pathway // Searstep Pathway', 'Branchloft Pathway // Boulderloft Pathway', 'Brightclimb Pathway // Grimclimb Pathway', 'Clearwater Pathway // Murkwater Pathway', 'Cragcrown Pathway // Timbercrown Pathway', 'Darkbore Pathway // Slitherbore Pathway', 'Hengegate Pathway // Mistgate Pathway', 'Needleverge Pathway // Pillarverge Pathway', 'Riverglide Pathway // Lavaglide Pathway'",
    ),
    (
        LandCycle::Scryland,
        "'Temple of Abandon', 'Temple of Deceit', 'Temple of Enlightenment', 'Temple of Epiphany', 'Temple of Malady', 'Temple of Malice', 'Temple of Mystery', 'Temple of Plenty', 'Temple of Silence', 'Temple of Triumph'",
    ),
    (
        LandCycle::Surveilland,
        "'Commercial District', 'Elegant Parlor', 'Hedge Maze', 'Lush Portico', 'Meticulous Archive', 'Raucous Theater', 'Shadowy Backstreet', 'Thundering Falls', 'Undercity Sewers', 'Underground Mortuary'",
    ),
    (
        LandCycle::Shadowland,
        "'Choked Estuary', 'Foreboding Ruins', 'Fortified Village', 'Frostboil Snarl', 'Furycalm Snarl', 'Game Trail', 'Necroblossom Snarl', 'Port Town', 'Shineshadow Snarl', 'Vineglimmer Snarl'",
    ),
    (
        LandCycle::Shockland,
        "'Blood Crypt', 'Breeding Pool', 'Godless Shrine', 'Hallowed Fountain', 'Overgrown Tomb', 'Sacred Foundry', 'Steam Vents', 'Stomping Ground', 'Temple Garden', 'Watery Grave'",
    ),
    (
        LandCycle::Slowland,
        "'Deathcap Glade', 'Deserted Beach', 'Dreamroot Cascade', 'Haunted Ridge', 'Overgrown Farmland', 'Rockfall Vale', 'Shattered Sanctum', 'Shipwreck Marsh', 'Stormcarved Coast', 'Sundown Pass'",
    ),
    (
        LandCycle::Storageland,
        "'Bottomless Vault', 'Calciform Pools', 'Crucible of the Spirit Dragon', 'Dreadship Reef', 'Dwarven Hold', 'Fungal Reaches', 'Hollow Trees', 'Icatian Store', 'Mage-Ring Network', 'Molten Slagheap', 'Saltcrusted Steppe', 'Sand Silos'",
    ),
    (
        LandCycle::Tangoland,
        "'Canopy Vista', 'Cinder Glade', 'Eclipsed Steppe', 'Prairie Stream', 'Radiant Summit', 'Scorched Geyser', 'Smoldering Marsh', 'Sodden Verdure', 'Sunken Hollow', 'Vernal Fen'",
    ),
    (
        LandCycle::Triome,
        "'Indatha Triome', 'Jetmir''s Garden', 'Ketria Triome', 'Raffine''s Tower', 'Raugrin Triome', 'Savai Triome', 'Spara''s Headquarters', 'Xander''s Lounge', 'Zagoth Triome', 'Ziatora''s Proving Ground'",
    ),
    (
        LandCycle::Triland,
        "'Arcane Sanctum', 'Crumbling Necropolis', 'Frontier Bivouac', 'Jungle Shrine', 'Mystic Monastery', 'Nomad Outpost', 'Opulent Palace', 'Sandsteppe Citadel', 'Savage Lands', 'Seaside Citadel'",
    ),
];

/// Commanders Scryfall's `is:duelcommander` leaves out although they're
/// legal in Duel Commander (its "banned as commander" list), copied from
/// `is:commander f:duel -is:duelcommander`. Backgrounds are excluded by rule.
const DUEL_BANNED_COMMANDERS: &str = "'Ajani, Nacatl Pariah // Ajani, Nacatl Avenger', 'Arahbo, Roar of the World', 'Derevi, Empyrial Tactician', 'Dihada, Binder of Wills', 'Edgar Markov', 'Edric, Spymaster of Trest', 'Eris, Roar of the Storm', 'Ezio Auditore da Firenze', 'Hogaak, Arisen Necropolis', 'Inalla, Archmage Ritualist', 'Krark, the Thumbless', 'Lumra, Bellow of the Woods', 'Minsc & Boo, Timeless Heroes', 'Old Stickfingers', 'Oloro, Ageless Ascetic', 'Omnath, Locus of Creation', 'Prime Speaker Vannifar', 'Raffine, Scheming Seer', 'Rograkh, Son of Rohgahh', 'Shorikai, Genesis Engine', 'Spider-Man 2099', 'Tamiyo, Inquisitive Student // Tamiyo, Seasoned Scholar', 'The Fantasticar', 'Urza, Lord High Artificer', 'Vial Smasher the Fierce', 'Yuriko, the Tiger''s Shadow'";

/// Same for `is:brawler` (`is:commander f:brawl -is:brawler`).
const BRAWL_BANNED_COMMANDERS: &str = "'Ajani, Nacatl Pariah // Ajani, Nacatl Avenger', 'Light-Paws, Emperor''s Voice', 'Minsc & Boo, Timeless Heroes', 'Old Stickfingers', 'Ragavan, Nimble Pilferer', 'Rusko, Clockmaker', 'Spider-Man 2099', 'Tajic, Legion''s Valor', 'Tamiyo, Inquisitive Student // Tamiyo, Seasoned Scholar', 'Yuriko, the Tiger''s Shadow'";

/// Numeric fields Scryfall compares on each face of a multi-faced card.
fn per_face(field: NumField) -> Option<&'static str> {
    match field {
        NumField::Power => Some("power"),
        NumField::Toughness => Some("toughness"),
        NumField::Loyalty => Some("loyalty"),
        NumField::Defense => Some("defense"),
        _ => None,
    }
}

fn stats_col(field: NumField) -> Option<&'static str> {
    match field {
        NumField::Illustrations => Some("illustrations"),
        NumField::Prints => Some("prints"),
        NumField::PaperPrints => Some("paper_prints"),
        NumField::Sets => Some("sets"),
        NumField::PaperSets => Some("paper_sets"),
        _ => None,
    }
}

/// `field` as a REAL (NULL when missing or not a number) on the row alias
/// `face` (`cards` or a `card_faces` alias) for the per-face stats; other
/// fields always come from `cards`.
fn num_expr(field: NumField, face: &str) -> String {
    // `∞` (Infinity Elemental) counts as huge: Scryfall's `pt>=20` finds it.
    let stat = |col: &str| {
        let c = format!("{face}.{col}");
        format!(
            "(CASE WHEN {} THEN CAST({c} AS REAL) WHEN {c} = '∞' THEN 1e9 END)",
            numeric_text(&c)
        )
    };
    match field {
        NumField::Cmc => "cards.cmc".into(),
        NumField::Power => stat("power"),
        NumField::Toughness => stat("toughness"),
        NumField::Loyalty => stat("loyalty"),
        NumField::Defense => stat("defense"),
        NumField::PowTou => format!("({} + {})", stat("power"), stat("toughness")),
        NumField::Usd => "cards.usd".into(),
        NumField::Eur => "cards.eur".into(),
        NumField::Tix => "cards.tix".into(),
        NumField::EdhrecRank => "cards.edhrec_rank".into(),
        NumField::Artists => "cards.artist_count".into(),
        f => format!(
            "(SELECT {} FROM oracle_stats WHERE oracle_stats.oracle_id = cards.oracle_id)",
            stats_col(f).unwrap_or("prints")
        ),
    }
}

/// `pt` only uses the card's (front) stats: Scryfall's `pt>=20` doesn't
/// find transformed back faces that reach 20.
fn has_face_stats(field: NumField) -> bool {
    per_face(field).is_some()
}

impl Compiler {
    /// Bind a parameter and return its placeholder.
    fn bind(&mut self, v: impl Into<Value>) -> String {
        self.params.push(v.into());
        format!("?{}", self.params.len())
    }

    fn expr(&mut self, e: &Expr) -> Option<String> {
        match e {
            Expr::And(xs) => {
                // SQLite evaluates AND left to right and short-circuits, so put
                // cheap terms first. Placeholders are numbered, so order is free.
                let mut xs: Vec<&Expr> = xs.iter().collect();
                xs.sort_by_key(|x| cost(x));
                self.join(xs, " AND ")
            }
            Expr::Or(xs) => self.join(xs.iter().collect(), " OR "),
            Expr::Not(x) => self.expr(x).map(|s| format!("(NOT {s})")),
            Expr::Filter(f) => self.filter(f),
        }
    }

    fn join(&mut self, xs: Vec<&Expr>, sep: &str) -> Option<String> {
        let parts: Vec<String> = xs.into_iter().filter_map(|x| self.expr(x)).collect();
        match parts.len() {
            0 => None,
            1 => parts.into_iter().next(),
            _ => Some(format!("({})", parts.join(sep))),
        }
    }

    fn filter(&mut self, f: &Filter) -> Option<String> {
        Some(match f {
            Filter::IncludeExtras | Filter::Option(_) => return None,
            // Both sides are folded, so a plain case-sensitive substring test
            // is enough (and has no wildcards to escape). A multi-faced card's
            // name joins its faces' names, so it contains any face substring.
            Filter::Name(v) => {
                let p = self.bind(v.clone());
                format!("(instr(cards.name_folded, {p}) > 0)")
            }
            Filter::ExactName(v) => {
                let p = self.bind(v.clone());
                format!(
                    "(cards.name_folded = {p} OR cards.id IN \
                     (SELECT card_id FROM card_faces WHERE name_folded = {p}))"
                )
            }
            Filter::Text { field, value } => self.text(*field, value),
            Filter::Keyword(v) => {
                let exact = self.bind(v.clone());
                // Cheap LIKE prefilter so json_each only runs on plausible rows.
                if v.contains(['"', '\\']) {
                    format!(
                        "EXISTS (SELECT 1 FROM json_each(cards.keywords) WHERE json_each.value = {exact} COLLATE NOCASE)"
                    )
                } else {
                    let pre = self.bind(contains_pattern(&format!("\"{v}\"")));
                    format!(
                        r"(cards.keywords LIKE {pre} ESCAPE '\' AND EXISTS (SELECT 1 FROM json_each(cards.keywords) WHERE json_each.value = {exact} COLLATE NOCASE))"
                    )
                }
            }
            Filter::Color { field, op, value } => self.color(*field, *op, *value),
            Filter::Number { field, op, value } => self.number(*field, *op, *value),
            Filter::CompareFields { left, op, right } => self.compare_fields(*left, *op, *right),
            Filter::ManaValueEven(even) => format!(
                "(cards.cmc = CAST(cards.cmc AS INTEGER) AND CAST(cards.cmc AS INTEGER) % 2 = {})",
                if *even { 0 } else { 1 }
            ),
            Filter::Regex { field, pattern } => self.regex(*field, pattern),
            Filter::Mana { op, cost } => self.mana(*op, cost),
            Filter::Devotion { op, cost } => self.devotion(*op, cost),
            Filter::Produces { op, value } => self.produces(*op, *value),
            Filter::Year { op, value } => self.year(*op, *value),
            Filter::Date { op, value } => self.date(*op, value),
            Filter::Rarity { op, value } => match (op, value.rank()) {
                (Op::Colon | Op::Eq, _) => {
                    format!("(cards.rarity = {})", self.bind(value.as_str().to_string()))
                }
                (Op::Ne, _) => format!(
                    "(cards.rarity != {})",
                    self.bind(value.as_str().to_string())
                ),
                (op, Some(rank)) => {
                    let p = self.bind(rank);
                    format!(
                        "(CASE WHEN (CASE cards.rarity WHEN 'common' THEN 0 WHEN 'uncommon' THEN 1 \
                         WHEN 'rare' THEN 2 WHEN 'mythic' THEN 3 END) {} {p} THEN 1 ELSE 0 END)",
                        cmp_sql(*op)
                    )
                }
                (_, None) => unreachable!("parser rejects ordered comparisons on special/bonus"),
            },
            Filter::Set(v) => format!("(cards.set_code = {})", self.bind(v.clone())),
            // Every set of the block of the given set (or of the block with
            // that code).
            Filter::Block(v) => {
                let p = self.bind(v.clone());
                format!(
                    "(cards.set_code IN (SELECT code FROM sets WHERE block_code = \
                     coalesce((SELECT block_code FROM sets WHERE code = {p}), {p})))"
                )
            }
            // The set's family: from its top-most parent, every set below
            // it (parent, siblings, children, the set itself).
            Filter::Group(v) => {
                let p = self.bind(v.clone());
                format!(
                    "(cards.set_code IN (WITH RECURSIVE up(code, parent) AS \
                     (SELECT code, parent_set_code FROM sets WHERE code = {p} \
                      UNION SELECT sets.code, sets.parent_set_code FROM sets JOIN up ON sets.code = up.parent), \
                     down(code) AS (SELECT code FROM up WHERE parent IS NULL \
                      UNION SELECT sets.code FROM sets JOIN down ON sets.parent_set_code = down.code) \
                     SELECT code FROM down UNION SELECT {p}))"
                )
            }
            Filter::SetType(v) => format!("(cards.set_type = {})", self.bind(v.clone())),
            Filter::In(v) => self.in_filter(v),
            Filter::New(field) => {
                let col = match field {
                    NewField::Rarity => "new_rarity",
                    NewField::Art => "new_art",
                    NewField::Artist => "new_artist",
                    NewField::Flavor => "new_flavor",
                    NewField::Frame => "new_frame",
                    NewField::Language => "new_language",
                };
                format!("(cards.{col} != 0)")
            }
            Filter::Border(v) => format!("(cards.border_color = {})", self.bind(v.clone())),
            Filter::Frame(FrameValue::Edition(v)) => {
                format!("(cards.frame = {})", self.bind(v.clone()))
            }
            Filter::Frame(FrameValue::Effect(v)) => {
                let p = self.bind(contains_pattern(&format!("\"{v}\"")));
                format!(r"(cards.frame_effects LIKE {p} ESCAPE '\')")
            }
            Filter::Stamp(v) => nz(&format!("cards.security_stamp = {}", self.bind(v.clone()))),
            Filter::Watermark(v) => {
                let p = self.bind(v.clone());
                format!(
                    "(CASE WHEN lower(cards.watermark) = {p} THEN 1 \
                     WHEN cards.id IN (SELECT card_id FROM card_faces WHERE lower(watermark) = {p}) THEN 1 \
                     ELSE 0 END)"
                )
            }
            Filter::Game(g) => format!("(cards.games LIKE '%\"{}\"%')", g.as_str()),
            Filter::Has(HasFlag::Indicator) => "(cards.color_indicator IS NOT NULL)".into(),
            Filter::Has(HasFlag::Watermark) => "(cards.watermark IS NOT NULL OR cards.id IN \
                 (SELECT card_id FROM card_faces WHERE watermark IS NOT NULL))"
                .into(),
            Filter::CollectorNumber { op, value } => match op {
                Op::Colon | Op::Eq => {
                    format!(
                        "(cards.collector_number = {} COLLATE NOCASE)",
                        self.bind(value.clone())
                    )
                }
                Op::Ne => format!(
                    "(cards.collector_number != {} COLLATE NOCASE)",
                    self.bind(value.clone())
                ),
                op => {
                    let n: i64 = value.parse().expect("validated by parser");
                    let p = self.bind(n);
                    format!(
                        "(CAST(cards.collector_number AS INTEGER) {} {p})",
                        cmp_sql(*op)
                    )
                }
            },
            Filter::Lang(LangValue::Code(v)) => format!("(cards.lang = {})", self.bind(v.clone())),
            Filter::Lang(LangValue::Any) => "1".into(),
            // The mask columns are NOT NULL, so these are always 0 or 1.
            Filter::Format { legality, format } => {
                let masks = match legality {
                    Legality::Legal => "(cards.legal_formats | cards.restricted_formats)",
                    Legality::Banned => "cards.banned_formats",
                    Legality::Restricted => "cards.restricted_formats",
                };
                format!("(({masks} & {}) != 0)", self.bind(i64::from(*format)))
            }
            Filter::Is(flag) => self.is_flag(flag),
        })
    }

    fn text(&mut self, field: TextField, value: &str) -> String {
        match field {
            TextField::Oracle | TextField::FullOracle if value.contains('~') => {
                let col = if field == TextField::Oracle {
                    "cards.oracle_text_plain"
                } else {
                    "cards.oracle_text"
                };
                // `~` is the card referring to itself: its name, a legendary
                // short name or "this creature"/"this spell"/…; `sf_selfref`
                // rewrites those to `~` (each face with its own name). Verified
                // on Scryfall: `o:"when ~ enters"` finds Llanowar Visionary
                // ("When this creature enters"), `o:"whenever ~ attacks"`
                // finds Alesha ("Whenever Alesha attacks").
                // Prefilter with `~` as a wildcard: cheap, and implied.
                let wild: Vec<String> = value.split('~').map(escape_like).collect();
                let pre = self.bind(format!("%{}%", wild.join("%")));
                let p = self.bind(contains_pattern(value));
                format!(
                    r"(CASE WHEN {col} LIKE {pre} ESCAPE '\' AND sf_selfref({col}, cards.name) LIKE {p} ESCAPE '\' THEN 1 ELSE 0 END)"
                )
            }
            TextField::Artist => {
                let p = self.bind(contains_pattern(value));
                format!(
                    r"(CASE WHEN cards.artist LIKE {p} ESCAPE '\' THEN 1 WHEN cards.artist_count > 1 AND cards.id IN (SELECT card_id FROM card_faces WHERE artist LIKE {p} ESCAPE '\') THEN 1 ELSE 0 END)"
                )
            }
            // Types match at word starts (`t:legend` finds Legendary), but a
            // value that is a whole type word somewhere matches only that
            // word: Scryfall's `t:plane` doesn't find planeswalkers (226,
            // not 487) and `t:fish` doesn't find Jellyfish. Whether it is a
            // whole word is an uncorrelated subquery, evaluated once.
            TextField::Type => {
                let whole = self.bind(format!("% {} %", escape_like(value)));
                let start = self.bind(format!("% {}%", escape_like(value)));
                format!(
                    r"(CASE WHEN EXISTS (SELECT 1 FROM cards AS w WHERE w.is_default = 1 AND w.set_type != 'memorabilia' AND ' ' || w.type_line || ' ' LIKE {whole} ESCAPE '\') THEN (' ' || cards.type_line || ' ' LIKE {whole} ESCAPE '\') ELSE (' ' || cards.type_line || ' ' LIKE {start} ESCAPE '\') END)"
                )
            }
            _ => {
                let col = match field {
                    TextField::Type => unreachable!(),
                    TextField::Oracle => "cards.oracle_text_plain",
                    TextField::FullOracle => "cards.oracle_text",
                    TextField::Flavor => "cards.flavor_text",
                    TextField::Artist => unreachable!(),
                };
                let p = self.bind(contains_pattern(value));
                format!(r"(CASE WHEN {col} LIKE {p} ESCAPE '\' THEN 1 ELSE 0 END)")
            }
        }
    }

    fn regex(&mut self, field: RegexField, pattern: &str) -> String {
        // Faces are put on their own lines too, so `^`/`$` anchor at face
        // boundaries (`name:/^ice$/` finds Fire // Ice).
        let text = match field {
            RegexField::Name => {
                "(cards.name || char(10) || replace(cards.name, ' // ', char(10)))".to_string()
            }
            RegexField::Type => {
                "(cards.type_line || char(10) || replace(cards.type_line, ' // ', char(10)))"
                    .to_string()
            }
            RegexField::Oracle => "cards.oracle_text_plain".into(),
            RegexField::FullOracle => "cards.oracle_text".into(),
            RegexField::Flavor => "cards.flavor_text".into(),
        };
        let p = self.bind(pattern.to_string());
        format!("(sf_regex({p}, {text}, cards.name) != 0)")
    }

    fn mana(&mut self, op: Op, cost: &ManaQuery) -> String {
        // Cheap prefilter for "contains": each plain symbol must appear in
        // the text (`{3}` vs `{2}` isn't textual, so generic is skipped).
        let mut pre = Vec::new();
        if matches!(op, Op::Colon | Op::Ge | Op::Gt | Op::Eq) {
            for sym in cost.symbols.keys() {
                if sym.len() == 1 {
                    pre.push(format!(
                        "instr(cards.mana_cost, {}) > 0",
                        self.bind(format!("{{{sym}}}"))
                    ));
                }
            }
        }
        let opc = self.bind(op_code(op));
        let q = self.bind(cost.to_braced());
        pre.push(format!("sf_mana(cards.mana_cost, {opc}, {q}) != 0"));
        nz(&pre.join(" AND "))
    }

    /// `devotion:` — permanents whose front face's mana cost has at least
    /// (`:`/`>=`) or exactly (`=`) as many symbols of the query's colors.
    /// Verified: `devotion:{u/b}{u/b}{u/b}` finds {5}{U}{U}{U} and {U}{B}{B}
    /// cards; `devotion:{g}{g}{g}` finds {1}{G/W}{G/W}{G/W}; `devotion={g}{g}`
    /// doesn't find {G}{G}{G}.
    fn devotion(&mut self, op: Op, cost: &ManaQuery) -> String {
        let mut mask = 0u8;
        let mut n = 0i64;
        for (sym, count) in &cost.symbols {
            let m = sym
                .split('/')
                .fold(0, |m, part| m | color::from_letters([part]));
            mask |= m;
            if m != 0 {
                n += i64::from(*count);
            }
        }
        let m = self.bind(i64::from(mask));
        let opc = self.bind(op_code(op));
        let n = self.bind(n);
        format!(
            "(CASE WHEN {} AND sf_devotion(cards.mana_cost, {m}, {opc}, {n}) THEN 1 ELSE 0 END)",
            front_permanent()
        )
    }

    /// `produces:` over `produced_mana` (colors plus `C`), like `c:`: `:`
    /// means "at least these". Verified: `produces=wu` 52, `produces:wu`
    /// 903, `produces:c` 692, `produces=c` 484 match Scryfall.
    fn produces(&mut self, op: Op, value: ColorValue) -> String {
        let col = "cards.produced_mana";
        let all = color::ALL | color::C;
        match value {
            ColorValue::Multicolor => {
                let n = popcount(col, color::ALL);
                match op {
                    Op::Ne => format!("({n} < 2)"),
                    _ => format!("({n} >= 2)"),
                }
            }
            ColorValue::Count(k) => {
                let k = self.bind(i64::from(k));
                format!("({} {} {k})", popcount(col, all), cmp_sql(op))
            }
            ColorValue::Mask(m) => {
                let op = if op == Op::Colon { Op::Ge } else { op };
                mask_cmp(self, col, op, m, all)
            }
        }
    }

    fn color(&mut self, field: ColorField, op: Op, value: ColorValue) -> String {
        // `§` stands for the colors column (card or face).
        let tmpl = match value {
            ColorValue::Multicolor => {
                let n = popcount("§", color::ALL);
                match op {
                    Op::Ne => format!("({n} < 2)"),
                    _ => format!("({n} >= 2)"),
                }
            }
            ColorValue::Count(k) => {
                let k = self.bind(i64::from(k));
                format!("({} {} {k})", popcount("§", color::ALL), cmp_sql(op))
            }
            ColorValue::Mask(mask) => {
                let op = match (op, field) {
                    // `c:c` means colorless, not "superset of nothing".
                    (Op::Colon, ColorField::Colors) if mask == 0 => Op::Eq,
                    (Op::Colon, ColorField::Colors) => Op::Ge,
                    (Op::Colon, ColorField::Identity) => Op::Le,
                    (op, _) => op,
                };
                mask_cmp(self, "§", op, mask, color::ALL)
            }
        };
        match field {
            ColorField::Identity => tmpl.replace('§', "cards.color_identity"),
            ColorField::Colors => format!(
                "(CASE WHEN cards.layout IN {FACE_COLOR_LAYOUTS} THEN \
                 EXISTS (SELECT 1 FROM card_faces f WHERE f.card_id = cards.id AND {}) ELSE {} END)",
                tmpl.replace('§', "f.colors"),
                tmpl.replace('§', "cards.colors"),
            ),
        }
    }

    fn number(&mut self, field: NumField, op: Op, value: f64) -> String {
        let p = self.bind(value);
        let cmp = cmp_sql(op);
        if let Some(col) = stats_col(field) {
            return format!(
                "(cards.oracle_id IS NOT NULL AND cards.oracle_id IN \
                 (SELECT oracle_id FROM oracle_stats WHERE {col} {cmp} {p}))"
            );
        }
        let top = nz(&format!("{} {cmp} {p}", num_expr(field, "cards")));
        if has_face_stats(field) {
            // Multi-faced cards may only have stats on their faces; match either face.
            format!(
                "({top} OR cards.id IN (SELECT card_id FROM card_faces f WHERE {} {cmp} {p}))",
                num_expr(field, "f")
            )
        } else {
            top
        }
    }

    fn compare_fields(&mut self, left: NumField, op: Op, right: NumField) -> String {
        let cmp = cmp_sql(op);
        let top = nz(&format!(
            "{} {cmp} {}",
            num_expr(left, "cards"),
            num_expr(right, "cards")
        ));
        if has_face_stats(left) || has_face_stats(right) {
            // Any face's value against any face's: Scryfall's `pow>tou`
            // finds Ambitious Farmhand (1/1) // Seasoned Cathar (3/3).
            format!(
                "({top} OR EXISTS (SELECT 1 FROM card_faces f, card_faces g \
                 WHERE f.card_id = cards.id AND g.card_id = cards.id AND {} {cmp} {}))",
                num_expr(left, "f"),
                num_expr(right, "g")
            )
        } else {
            top
        }
    }

    /// `released_at` is `YYYY-MM-DD`, so years become string ranges (index-friendly).
    fn year(&mut self, op: Op, y: i32) -> String {
        let start = format!("{y:04}");
        let next = format!("{:04}", y + 1);
        match op {
            Op::Colon | Op::Eq => {
                let a = self.bind(start);
                let b = self.bind(next);
                format!("(cards.released_at >= {a} AND cards.released_at < {b})")
            }
            Op::Ne => {
                let a = self.bind(start);
                let b = self.bind(next);
                format!("(cards.released_at < {a} OR cards.released_at >= {b})")
            }
            Op::Lt => format!("(cards.released_at < {})", self.bind(start)),
            Op::Le => format!("(cards.released_at < {})", self.bind(next)),
            Op::Gt => format!("(cards.released_at >= {})", self.bind(next)),
            Op::Ge => format!("(cards.released_at >= {})", self.bind(start)),
        }
    }

    fn date(&mut self, op: Op, value: &DateValue) -> String {
        let rhs = match value {
            DateValue::Date(d) => self.bind(d.clone()),
            DateValue::Today => "date('now')".to_string(),
            // The set's release date from `sets`, else its earliest card's.
            DateValue::Set(code) => {
                let p = self.bind(code.clone());
                format!(
                    "coalesce((SELECT released_at FROM sets WHERE code = {p}), \
                     (SELECT min(released_at) FROM cards WHERE set_code = {p}))"
                )
            }
        };
        nz(&format!("cards.released_at {} {rhs}", cmp_sql(op)))
    }

    /// `in:` — some printing of the same Oracle card (any language) has it.
    fn in_filter(&mut self, v: &InValue) -> String {
        let cond = match v {
            InValue::Set(s) => format!("set_code = {}", self.bind(s.clone())),
            InValue::Rarity(r) => format!("rarity = {}", self.bind(r.as_str().to_string())),
            InValue::Lang(l) => format!("lang = {}", self.bind(l.clone())),
            InValue::Game(g) => format!("games LIKE '%\"{}\"%'", g.as_str()),
            InValue::SetType(t) => format!("set_type = {}", self.bind(t.clone())),
            InValue::Booster => "booster != 0".to_string(),
        };
        format!(
            "(cards.oracle_id IS NOT NULL AND cards.oracle_id IN \
             (SELECT oracle_id FROM cards WHERE {cond} AND oracle_id IS NOT NULL))"
        )
    }

    fn is_flag(&mut self, flag: &IsFlag) -> String {
        let json_has = |col: &str, v: &str| format!("(cards.{col} LIKE '%\"{v}\"%')");
        match flag {
            // Verified: `is:dfc` (3065) counts art series cards and is the
            // same as with include:extras.
            IsFlag::Dfc => format!("(cards.layout IN {FACE_COLOR_LAYOUTS})"),
            IsFlag::Mdfc => "(cards.layout = 'modal_dfc')".into(),
            IsFlag::Transform => "(cards.layout = 'transform')".into(),
            IsFlag::Meld => "(cards.layout = 'meld')".into(),
            IsFlag::MeldPart => nz("cards.meld_role = 'meld_part'"),
            IsFlag::MeldResult => nz("cards.meld_role = 'meld_result'"),
            IsFlag::Split => "(cards.layout = 'split')".into(),
            IsFlag::Flip => "(cards.layout = 'flip')".into(),
            IsFlag::Adventure => "(cards.layout = 'adventure')".into(),
            IsFlag::Leveler => "(cards.layout = 'leveler')".into(),
            IsFlag::Spell => spell_sql(),
            IsFlag::Permanent => permanent_sql(),
            // 8346 on Scryfall, 8349 here.
            IsFlag::Historic => nz(
                "cards.type_line LIKE '%Legendary%' OR cards.type_line LIKE '%Artifact%' \
                 OR cards.type_line LIKE '%Saga%'",
            ),
            // A creature with a party subtype, or a changeling (3905 on Scryfall, 3903 here).
            IsFlag::Party => nz(&format!(
                "cards.type_line LIKE '%Creature%' AND ({} OR {})",
                subtype_any(&["Cleric", "Rogue", "Warrior", "Wizard"]),
                CHANGELING
            )),
            // Any outlaw subtype (Kindred too), or a changeling (1359 / 1357).
            IsFlag::Outlaw => nz(&format!(
                "{} OR {}",
                subtype_any(&["Assassin", "Mercenary", "Pirate", "Rogue", "Warlock"]),
                CHANGELING
            )),
            // Bulleted modes, except "choose Khans or Dragons." Sieges and
            // the like, or Spree's "+ {cost} —" modes (824 / 818).
            IsFlag::Modal => nz(
                "(cards.oracle_text LIKE '%• %' AND NOT sf_re('choose [A-Z]\\w* or [A-Z]\\w*\\.', cards.oracle_text)) \
                 OR cards.oracle_text LIKE '%' || char(10) || '+ {%' OR cards.oracle_text LIKE '+ {%'",
            ),
            // The front face is a creature (not a land) with no rules text
            // but reminder text (364 / 364).
            IsFlag::Vanilla => format!(
                "(CASE WHEN {FRONT_TYPE} LIKE '%Creature%' AND {FRONT_TYPE} NOT LIKE '%Land%' \
                 AND (CASE WHEN instr(cards.type_line, ' // ') = 0 \
                      THEN trim(coalesce(cards.oracle_text_plain, '')) = '' \
                      ELSE EXISTS (SELECT 1 FROM card_faces f WHERE f.card_id = cards.id \
                           AND f.face_index = 0 AND trim(coalesce(f.oracle_text_plain, '')) = '') END) \
                 THEN 1 ELSE 0 END)"
            ),
            // 1096 / 1088.
            IsFlag::FrenchVanilla => nz(
                "cards.type_line LIKE '%Creature%' AND cards.type_line NOT LIKE '% // %' \
                 AND cards.keywords != '[]' \
                 AND sf_frenchvanilla(cards.oracle_text_plain, cards.keywords)",
            ),
            // Mana value 2 and a 2/2 creature face (1072 / 1071).
            IsFlag::Bear => "(cards.cmc = 2 AND ((CASE WHEN cards.type_line LIKE '%Creature%' AND cards.power = '2' \
                 AND cards.toughness = '2' THEN 1 ELSE 0 END) OR cards.id IN (SELECT card_id FROM card_faces \
                 WHERE type_line LIKE '%Creature%' AND power = '2' AND toughness = '2')))"
                .into(),
            // A land whose text makes itself a creature (51 / 51).
            IsFlag::Manland => format!(
                "(CASE WHEN {FRONT_TYPE} LIKE '%Land%' AND cards.oracle_text_plain LIKE '%become%creature%' \
                 AND sf_re('(?i)(~|this land|this permanent|\\bit) becomes? (a|an) [^.]*creature', \
                 sf_selfref(cards.oracle_text_plain, cards.name)) THEN 1 ELSE 0 END)"
            ),
            // A hybrid symbol in the front face's cost; Phyrexian mono-color
            // symbols aren't hybrid (624 / 624).
            IsFlag::Hybrid => nz(&format!("{FRONT_COST} GLOB '*{{?/[WUBRG]*'")),
            // A Phyrexian symbol in the cost or the text (73 / 73).
            IsFlag::Phyrexian => nz(
                "cards.mana_cost GLOB '*/P}*' OR cards.mana_cost LIKE '%{P}%' \
                 OR cards.oracle_text GLOB '*/P}*'",
            ),
            IsFlag::Funny => FUNNY.into(),
            IsFlag::Commander => commander_sql(),
            // Commanders and planeswalkers legal in Brawl (2548 / 2555).
            IsFlag::Brawler => {
                let bit = crate::model::format::bit("brawl").unwrap_or(0);
                format!(
                    "(CASE WHEN ((cards.legal_formats | cards.restricted_formats) & {bit}) != 0 \
                     AND ({} OR ({FRONT_TYPE} LIKE '%Legendary%' AND {FRONT_TYPE} LIKE '%Planeswalker%')) \
                     AND cards.name NOT IN ({BRAWL_BANNED_COMMANDERS}) THEN 1 ELSE 0 END)",
                    commander_sql()
                )
            }
            IsFlag::Companion => "(cards.keywords LIKE '%\"Companion\"%')".into(),
            // Legal in Duel Commander, a commander but not a Background (3708 / 3710).
            IsFlag::DuelCommander => {
                let bit = crate::model::format::bit("duel").unwrap_or(0);
                format!(
                    "(CASE WHEN ((cards.legal_formats | cards.restricted_formats) & {bit}) != 0 \
                     AND {} AND {FRONT_TYPE} NOT LIKE '%Background%' \
                     AND cards.name NOT IN ({DUEL_BANNED_COMMANDERS}) THEN 1 ELSE 0 END)",
                    commander_sql()
                )
            }
            // Planeswalkers legal in Oathbreaker (305 / 305).
            IsFlag::Oathbreaker => {
                let bit = crate::model::format::bit("oathbreaker").unwrap_or(0);
                format!(
                    "(CASE WHEN {FRONT_TYPE} LIKE '%Planeswalker%' \
                     AND ((cards.legal_formats | cards.restricted_formats) & {bit}) != 0 THEN 1 ELSE 0 END)"
                )
            }
            // Any partner mechanic on a legendary card, Backgrounds, and
            // the Doctors (228 / 228).
            IsFlag::Partner => format!(
                "(CASE WHEN {FRONT_TYPE} LIKE '%Background%' THEN 1 \
                 WHEN {FRONT_TYPE} LIKE '%Legendary%' AND (cards.keywords LIKE '%\"Partner%' \
                 OR cards.keywords LIKE '%\"Friends forever\"%' OR cards.keywords LIKE '%\"Doctor''s companion\"%' \
                 OR instr(cards.oracle_text, 'Choose a Background') > 0 \
                 OR instr(cards.oracle_text, 'Friends forever') > 0 \
                 OR instr(cards.oracle_text, 'Partner') > 0 \
                 OR cards.type_line LIKE '%Time Lord Doctor%') THEN 1 ELSE 0 END)"
            ),
            IsFlag::GameChanger => "(cards.game_changer != 0)".into(),
            IsFlag::Reserved => "(cards.reserved != 0)".into(),
            IsFlag::FullArt => "(cards.full_art != 0)".into(),
            IsFlag::Foil => json_has("finishes", "foil"),
            IsFlag::NonFoil => json_has("finishes", "nonfoil"),
            IsFlag::Etched => json_has("finishes", "etched"),
            IsFlag::Glossy => format!(
                "({} OR {})",
                json_has("finishes", "glossy"),
                json_has("promo_types", "glossy")
            ),
            IsFlag::Hires => "(cards.highres_image != 0)".into(),
            // Verified: 5170 on Scryfall, 5171 here.
            IsFlag::UniversesBeyond => json_has("promo_types", "universesbeyond"),
            IsFlag::Default => format!("(1 - {ATYPICAL})"),
            IsFlag::Atypical => ATYPICAL.into(),
            IsFlag::NewFrame => "(cards.frame = '2015')".into(),
            IsFlag::OldFrame => "(cards.frame IN ('1993', '1997'))".into(),
            IsFlag::Masterpiece => "(cards.set_type = 'masterpiece')".into(),
            IsFlag::FrameEffect(e) => {
                let p = self.bind(contains_pattern(&format!("\"{e}\"")));
                format!(r"(cards.frame_effects LIKE {p} ESCAPE '\')")
            }
            IsFlag::Digital => "(cards.digital != 0)".into(),
            IsFlag::Alchemy => "(cards.set_type = 'alchemy')".into(),
            IsFlag::Promo => "(cards.promo != 0)".into(),
            IsFlag::Spotlight => "(cards.story_spotlight != 0)".into(),
            IsFlag::ScryfallPreview => nz("cards.preview_source = 'Scryfall'"),
            IsFlag::Booster => "(cards.booster != 0)".into(),
            IsFlag::PromoType(t) => {
                let p = self.bind(contains_pattern(&format!("\"{t}\"")));
                format!(r"(cards.promo_types LIKE {p} ESCAPE '\')")
            }
            IsFlag::Reprint => "(cards.reprint != 0)".into(),
            // Printed in a single set (16395 on Scryfall, 16404 here).
            IsFlag::Unique => "(cards.oracle_id IS NOT NULL AND cards.oracle_id IN \
                 (SELECT oracle_id FROM oracle_stats WHERE sets = 1))"
                .into(),
            IsFlag::Land(cycle) => {
                let names = LAND_CYCLES
                    .iter()
                    .find(|(c, _)| c == cycle)
                    .map(|(_, n)| *n)
                    .unwrap_or("''");
                format!("(cards.name IN ({names}))")
            }
        }
    }
}

/// `col & {mask}` compared with `op` against `mask`, where `all` is every
/// bit the column can have.
fn mask_cmp(c: &mut Compiler, col: &str, op: Op, mask: u8, all: u8) -> String {
    let outside = i64::from(all & !mask);
    let mask = i64::from(mask);
    match op {
        Op::Colon | Op::Eq => format!("({col} = {})", c.bind(mask)),
        Op::Ne => format!("({col} != {})", c.bind(mask)),
        Op::Ge => {
            let m = c.bind(mask);
            format!("(({col} & {m}) = {m})")
        }
        Op::Gt => {
            let m = c.bind(mask);
            format!("(({col} & {m}) = {m} AND {col} != {m})")
        }
        Op::Le => format!("(({col} & {}) = 0)", c.bind(outside)),
        Op::Lt => {
            let o = c.bind(outside);
            let m = c.bind(mask);
            format!("(({col} & {o}) = 0 AND {col} != {m})")
        }
    }
}

/// Number of bits of `bits` set in `col`.
fn popcount(col: &str, bits: u8) -> String {
    let parts: Vec<String> = (0..8)
        .map(|i| 1u8 << i)
        .filter(|b| bits & b != 0)
        .map(|b| format!("(({col} & {b}) != 0)"))
        .collect();
    format!("({})", parts.join(" + "))
}

/// One of `subtypes` after the type line's dash.
fn subtype_any(subtypes: &[&str]) -> String {
    let tail = "substr(cards.type_line, instr(cards.type_line, '—'))";
    let ors: Vec<String> = subtypes
        .iter()
        .map(|s| format!("instr({tail}, '{s}') > 0"))
        .collect();
    format!(
        "(instr(cards.type_line, '—') > 0 AND ({}))",
        ors.join(" OR ")
    )
}

/// Has every creature type: Changeling, or "<name> / This creature is every
/// creature type" about itself.
const CHANGELING: &str = "(cards.keywords LIKE '%\"Changeling\"%' OR (cards.oracle_text_plain LIKE '%is every creature type%' \
    AND sf_selfref(cards.oracle_text_plain, cards.name) LIKE '%~ is every creature type%'))";

fn perm_type(t: &str) -> String {
    format!(
        "({t} NOT LIKE '%Instant%' AND {t} NOT LIKE '%Sorcery%' AND ({t} LIKE '%Artifact%' \
         OR {t} LIKE '%Creature%' OR {t} LIKE '%Enchantment%' OR {t} LIKE '%Land%' \
         OR {t} LIKE '%Planeswalker%' OR {t} LIKE '%Battle%'))"
    )
}

/// The front face is a permanent (devotion counts permanents' costs).
fn front_permanent() -> String {
    nz(&perm_type(FRONT_TYPE))
}

/// A permanent type (not instant/sorcery) on the front or the back face
/// (26590 on Scryfall, 26597 here).
fn permanent_sql() -> String {
    format!(
        "(CASE WHEN {} THEN 1 WHEN {} THEN 1 ELSE 0 END)",
        perm_type(FRONT_TYPE),
        perm_type(BACK_TYPE)
    )
}

/// Cast as a spell: the front face isn't a land, conspiracy, attraction,
/// contraption, sticker sheet, dungeon or a non-traditional card (32714 on
/// Scryfall, 32721 here).
fn spell_sql() -> String {
    let t = FRONT_TYPE;
    format!(
        "(CASE WHEN cards.layout NOT IN ('token', 'double_faced_token', 'emblem', 'planar', 'scheme', \
         'vanguard', 'art_series') AND {t} NOT LIKE '%Land%' AND {t} NOT LIKE '%Conspiracy%' \
         AND {t} NOT LIKE '%Attraction%' AND {t} NOT LIKE '%Contraption%' AND {t} NOT LIKE '%Stickers%' \
         AND {t} NOT LIKE '%Dungeon%' AND {t} NOT LIKE 'Card%' THEN 1 ELSE 0 END)"
    )
}

/// Can be your commander: a legendary creature or Background (front face),
/// a legendary Vehicle or Spacecraft with power, or "can be your commander"
/// (3925 on Scryfall, 3940 here).
pub(crate) fn commander_sql() -> String {
    format!(
        "(CASE WHEN {FRONT_TYPE} LIKE '%Legendary%' AND ({FRONT_TYPE} LIKE '%Creature%' \
         OR {FRONT_TYPE} LIKE '%Background%') THEN 1 \
         WHEN {FRONT_TYPE} LIKE '%Legendary%' AND ({FRONT_TYPE} LIKE '%Vehicle%' \
         OR {FRONT_TYPE} LIKE '%Spacecraft%') AND cards.power IS NOT NULL THEN 1 \
         WHEN cards.oracle_text LIKE '%can be your commander%' THEN 1 ELSE 0 END)"
    )
}

/// Rough relative cost of evaluating `e` on one row.
fn cost(e: &Expr) -> u8 {
    match e {
        Expr::And(xs) | Expr::Or(xs) => xs.iter().map(cost).max().unwrap_or(0),
        Expr::Not(x) => cost(x),
        Expr::Filter(f) => match f {
            Filter::Regex { .. } => 6,
            Filter::Text {
                field: TextField::Oracle | TextField::FullOracle,
                value,
            } if value.contains('~') => 5,
            Filter::Mana { .. } | Filter::Devotion { .. } => 4,
            Filter::Text {
                field: TextField::Oracle | TextField::FullOracle | TextField::Flavor,
                ..
            } => 3,
            Filter::Text { .. } => 2,
            Filter::Number {
                field: NumField::Power | NumField::Toughness | NumField::Loyalty | NumField::Defense,
                ..
            } => 2,
            Filter::CompareFields { .. } | Filter::Color { .. } => 2,
            Filter::Is(flag) => match flag {
                IsFlag::Modal
                | IsFlag::Manland
                | IsFlag::FrenchVanilla
                | IsFlag::Outlaw
                | IsFlag::Party => 4,
                IsFlag::Commander
                | IsFlag::Brawler
                | IsFlag::DuelCommander
                | IsFlag::Permanent
                | IsFlag::Spell
                | IsFlag::Vanilla
                | IsFlag::Historic
                | IsFlag::Partner
                | IsFlag::Phyrexian
                | IsFlag::Default
                | IsFlag::Atypical => 2,
                _ => 1,
            },
            Filter::Keyword(_) | Filter::In(_) | Filter::Group(_) | Filter::Block(_) => 3,
            // Integer and short-column tests, including the legality masks.
            _ => 1,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::parse;

    #[test]
    fn user_text_is_always_bound() {
        let q = r#"o:"'; DROP TABLE cards; --" t:x' a:"%_\\" kw:"fly'" !"a' or 1=1""#;
        let c = compile(&parse(q).unwrap());
        let sql = c.sql.unwrap();
        assert!(!sql.contains("DROP"), "{sql}");
        assert!(!sql.contains("x'"), "{sql}");
        assert!(!sql.contains("1=1"), "{sql}");
    }

    #[test]
    fn like_escaping() {
        assert_eq!(contains_pattern(r"50%_a\b"), r"%50\%\_a\\b%");
        assert_eq!(
            like_escaped("x"),
            r"replace(replace(replace(x, '\', '\\'), '%', '\%'), '_', '\_')"
        );
    }

    #[test]
    fn literals_are_quoted() {
        assert_eq!(lit("Jetmir's Garden"), "'Jetmir''s Garden'");
        // The name lists are valid SQL string lists.
        let conn = crate::db::open_in_memory().unwrap();
        for (_, names) in LAND_CYCLES {
            conn.prepare(&format!("SELECT 1 WHERE 'x' IN ({names})"))
                .unwrap();
        }
        conn.prepare(&format!("SELECT 1 WHERE 'x' IN ({DUEL_BANNED_COMMANDERS})"))
            .unwrap();
        conn.prepare(&format!(
            "SELECT 1 WHERE 'x' IN ({BRAWL_BANNED_COMMANDERS})"
        ))
        .unwrap();
    }

    #[test]
    fn include_extras_is_lifted_out() {
        let c = compile(&parse("include:extras").unwrap());
        assert!(c.settings.include_extras);
        assert!(c.sql.is_none());
        let c = compile(&parse("bolt or -include:extras").unwrap());
        assert!(c.settings.include_extras);
        assert_eq!(c.sql.as_deref(), Some("(instr(cards.name_folded, ?1) > 0)"));
    }

    #[test]
    fn options_are_lifted_out_last_wins() {
        let e = Expr::And(vec![
            Expr::Filter(Filter::Name("bolt".into())),
            Expr::Not(Box::new(Expr::Filter(Filter::Option(QueryOption::Order(
                OrderKey::Cmc,
            ))))),
            Expr::Or(vec![
                Expr::Filter(Filter::Option(QueryOption::Unique(Unique::Art))),
                Expr::Filter(Filter::Option(QueryOption::Order(OrderKey::Usd))),
            ]),
        ]);
        let c = compile(&e);
        assert_eq!(c.sql.as_deref(), Some("(instr(cards.name_folded, ?1) > 0)"));
        assert_eq!(c.settings.order, Some(OrderKey::Usd));
        assert_eq!(c.settings.unique, Some(Unique::Art));
    }

    #[test]
    fn reveals() {
        let s = |e: Expr| compile(&e).settings;
        let t = |v: &str| {
            Expr::Filter(Filter::Text {
                field: TextField::Type,
                value: v.into(),
            })
        };
        assert!(s(t("plane")).reveal_planes);
        assert!(!s(t("planeswalker")).reveal_planes);
        assert!(s(t("legendary token")).reveal_tokens);
        assert!(s(Expr::Not(Box::new(Expr::Filter(Filter::Set("lea".into()))))).reveal_all);
        assert!(s(Expr::Filter(Filter::Is(IsFlag::Funny))).reveal_funny);
        assert!(s(Expr::Filter(Filter::Lang(LangValue::Any))).any_lang);
        assert_eq!(
            visibility(&s(Expr::Filter(Filter::IncludeExtras))).as_deref(),
            Some("cards.is_default = 1")
        );
        let all = Settings {
            reveal_all: true,
            any_lang: true,
            ..Default::default()
        };
        assert_eq!(visibility(&all), None);
    }

    #[test]
    fn cheap_terms_first() {
        let c = compile(&parse("o:draw t:elf f:modern").unwrap());
        let sql = c.sql.unwrap();
        let pos = |needle: &str| {
            sql.find(needle)
                .unwrap_or_else(|| panic!("{needle} in {sql}"))
        };
        assert!(pos("legal_formats") < pos("type_line"), "{sql}");
        assert!(pos("type_line") < pos("oracle_text"), "{sql}");
        // Placeholders still line up with their parameters.
        let modern = crate::model::format::bit("modern").unwrap();
        assert_eq!(c.params[0], Value::Integer(modern.into()));
        assert!(sql.contains("& ?1) != 0"), "{sql}");
        assert_eq!(c.params[1], Value::Text("% elf %".into()));
        assert_eq!(c.params[2], Value::Text("% elf%".into()));
        assert_eq!(c.params[3], Value::Text("%draw%".into()));
    }

    #[test]
    fn legality_masks() {
        let sql = |q: &str| compile(&parse(q).unwrap()).sql.unwrap();
        assert_eq!(
            sql("f:vintage"),
            "(((cards.legal_formats | cards.restricted_formats) & ?1) != 0)"
        );
        assert_eq!(sql("banned:legacy"), "((cards.banned_formats & ?1) != 0)");
        assert_eq!(
            sql("restricted:vintage"),
            "((cards.restricted_formats & ?1) != 0)"
        );
    }

    /// Every filter and flag compiles to SQL SQLite accepts, evaluating to
    /// 0/1 on an empty table.
    #[test]
    fn every_filter_compiles() {
        let conn = crate::db::open_in_memory().unwrap();
        let mana = ManaQuery::parse_query("2WW").unwrap();
        let mut filters = vec![
            Filter::Name("x".into()),
            Filter::ExactName("x".into()),
            Filter::Keyword("flying".into()),
            Filter::ManaValueEven(true),
            Filter::Mana {
                op: Op::Lt,
                cost: mana.clone(),
            },
            Filter::Devotion {
                op: Op::Colon,
                cost: mana.clone(),
            },
            Filter::Produces {
                op: Op::Colon,
                value: ColorValue::Mask(color::C),
            },
            Filter::Produces {
                op: Op::Eq,
                value: ColorValue::Count(2),
            },
            Filter::Produces {
                op: Op::Colon,
                value: ColorValue::Multicolor,
            },
            Filter::Year {
                op: Op::Ge,
                value: 2000,
            },
            Filter::Date {
                op: Op::Gt,
                value: DateValue::Set("ori".into()),
            },
            Filter::Date {
                op: Op::Le,
                value: DateValue::Today,
            },
            Filter::Date {
                op: Op::Eq,
                value: DateValue::Date("2020-01-01".into()),
            },
            Filter::Rarity {
                op: Op::Ge,
                value: Rarity::Rare,
            },
            Filter::Set("lea".into()),
            Filter::Block("wwk".into()),
            Filter::Group("ecc".into()),
            Filter::SetType("core".into()),
            Filter::New(NewField::Art),
            Filter::Border("black".into()),
            Filter::Frame(FrameValue::Edition("2015".into())),
            Filter::Frame(FrameValue::Effect("showcase".into())),
            Filter::Stamp("oval".into()),
            Filter::Watermark("orzhov".into()),
            Filter::Game(Game::Arena),
            Filter::Has(HasFlag::Indicator),
            Filter::Has(HasFlag::Watermark),
            Filter::CollectorNumber {
                op: Op::Gt,
                value: "5".into(),
            },
            Filter::Lang(LangValue::Code("ja".into())),
            Filter::Lang(LangValue::Any),
            Filter::Format {
                legality: Legality::Legal,
                format: 1,
            },
        ];
        for field in [
            TextField::Type,
            TextField::Oracle,
            TextField::FullOracle,
            TextField::Flavor,
            TextField::Artist,
        ] {
            filters.push(Filter::Text {
                field,
                value: "a ~ b".into(),
            });
            filters.push(Filter::Text {
                field,
                value: "ab".into(),
            });
        }
        for field in [
            RegexField::Name,
            RegexField::Type,
            RegexField::Oracle,
            RegexField::FullOracle,
            RegexField::Flavor,
        ] {
            filters.push(Filter::Regex {
                field,
                pattern: "^~ deals".into(),
            });
        }
        for field in [ColorField::Colors, ColorField::Identity] {
            for value in [
                ColorValue::Mask(3),
                ColorValue::Mask(0),
                ColorValue::Multicolor,
                ColorValue::Count(2),
            ] {
                for op in [Op::Colon, Op::Eq, Op::Ne, Op::Lt, Op::Le, Op::Gt, Op::Ge] {
                    filters.push(Filter::Color { field, op, value });
                }
            }
        }
        use NumField::*;
        let nums = [
            Cmc,
            Power,
            Toughness,
            PowTou,
            Loyalty,
            Defense,
            Usd,
            Eur,
            Tix,
            EdhrecRank,
            Artists,
            Illustrations,
            Prints,
            PaperPrints,
            Sets,
            PaperSets,
        ];
        for field in nums {
            filters.push(Filter::Number {
                field,
                op: Op::Ge,
                value: 1.0,
            });
            filters.push(Filter::CompareFields {
                left: field,
                op: Op::Gt,
                right: Toughness,
            });
        }
        for v in [
            InValue::Set("lea".into()),
            InValue::Rarity(Rarity::Rare),
            InValue::Lang("ru".into()),
            InValue::Game(Game::Mtgo),
            InValue::SetType("core".into()),
        ] {
            filters.push(Filter::In(v));
        }
        use IsFlag::*;
        let mut flags = vec![
            Dfc,
            Mdfc,
            Transform,
            Meld,
            MeldPart,
            MeldResult,
            Split,
            Flip,
            Adventure,
            Leveler,
            Spell,
            Permanent,
            Historic,
            Party,
            Outlaw,
            Modal,
            Vanilla,
            FrenchVanilla,
            Bear,
            Manland,
            Hybrid,
            Phyrexian,
            Funny,
            Commander,
            Brawler,
            Companion,
            DuelCommander,
            Oathbreaker,
            Partner,
            GameChanger,
            Reserved,
            FullArt,
            Foil,
            NonFoil,
            Etched,
            Glossy,
            Hires,
            UniversesBeyond,
            Default,
            Atypical,
            NewFrame,
            OldFrame,
            Masterpiece,
            FrameEffect("showcase".into()),
            Digital,
            Alchemy,
            Promo,
            Spotlight,
            ScryfallPreview,
            Booster,
            PromoType("judgegift".into()),
            Reprint,
            Unique,
        ];
        for (cycle, _) in LAND_CYCLES {
            flags.push(Land(*cycle));
        }
        filters.extend(flags.into_iter().map(Filter::Is));
        for f in filters {
            let e = Expr::Not(Box::new(Expr::Filter(f.clone())));
            let c = compile(&e);
            let sql = format!("SELECT count(*) FROM cards WHERE {}", c.sql.unwrap());
            let n: i64 = conn
                .query_row(&sql, rusqlite::params_from_iter(c.params), |r| r.get(0))
                .unwrap_or_else(|e| panic!("{f:?}: {e}\n{sql}"));
            assert_eq!(n, 0);
        }
    }
}

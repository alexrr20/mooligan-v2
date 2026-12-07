//! [`Expr`] → SQL `WHERE` fragment over `cards`, with bound parameters.
//!
//! Rules:
//! - User input only ever reaches SQL as a bound parameter (`?N`). Literals in
//!   the generated SQL are fixed strings from this file.
//! - Every leaf evaluates to 0 or 1, never NULL (nullable columns are wrapped in
//!   `CASE WHEN … THEN 1 ELSE 0 END`), so `-term` is the exact complement of
//!   `term`. Not `coalesce(a AND b, 0)`: inside a function argument SQLite
//!   evaluates both sides of AND, which made `o:"~ …"` 2x slower.

use rusqlite::types::Value;

use super::ast::*;
use crate::model::color;

pub(crate) struct Compiled {
    /// `None` when the query has no row conditions (e.g. only `include:extras`).
    pub sql: Option<String>,
    pub params: Vec<Value>,
    pub include_extras: bool,
}

pub(crate) fn compile(expr: &Expr) -> Compiled {
    let mut c = Compiler {
        params: Vec::new(),
        include_extras: false,
    };
    let sql = c.expr(expr);
    Compiled {
        sql,
        params: c.params,
        include_extras: c.include_extras,
    }
}

struct Compiler {
    params: Vec<Value>,
    include_extras: bool,
}

/// Single-row `NOT NULL`-safe test that a TEXT stat (power, toughness, loyalty, defense)
/// is a plain number such as `3`, `-1` or `.5`, i.e. not `*`, `1+*` or `X`.
fn numeric_text(col: &str) -> String {
    format!("(trim({col}, '0123456789.-') = '' AND {col} GLOB '*[0-9]*')")
}

/// SQL that escapes `col` for use inside a LIKE pattern with `ESCAPE '\'`.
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

/// Rows hidden unless the query says `include:extras`.
pub(crate) const DEFAULT_FILTER: &str =
    "cards.layout NOT IN ('token', 'double_faced_token', 'emblem', 'art_series')";

/// Front face of a combined `type_line` ("A // B" → "A").
const FRONT_TYPE: &str = "substr(cards.type_line, 1, instr(cards.type_line || ' // ', ' // ') - 1)";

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
            Filter::IncludeExtras => {
                self.include_extras = true;
                return None;
            }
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
            Filter::Text {
                field: TextField::Oracle,
                value,
            } if value.contains('~') => {
                // `~` is the card's name: substitute it inside SQL, escaped for LIKE.
                // Faces are checked too since their text names the face, not "A // B".
                // Prefilter with `~` as a wildcard: cheap, and implied by both branches
                // because a multi-faced card's oracle_text contains its faces' text.
                let wild: Vec<String> = value.split('~').map(escape_like).collect();
                let pre = self.bind(format!("%{}%", wild.join("%")));
                let p = self.bind(contains_pattern(value));
                format!(
                    r"(CASE WHEN cards.oracle_text LIKE {pre} ESCAPE '\' AND (cards.oracle_text LIKE replace({p}, '~', {}) ESCAPE '\' OR cards.id IN (SELECT card_id FROM card_faces WHERE oracle_text LIKE replace({p}, '~', {}) ESCAPE '\')) THEN 1 ELSE 0 END)",
                    like_escaped("cards.name"),
                    like_escaped("card_faces.name"),
                )
            }
            Filter::Text { field, value } => {
                let col = match field {
                    TextField::Type => "cards.type_line",
                    TextField::Oracle => "cards.oracle_text",
                    TextField::Artist => "cards.artist",
                };
                let p = self.bind(contains_pattern(value));
                format!(r"(CASE WHEN {col} LIKE {p} ESCAPE '\' THEN 1 ELSE 0 END)")
            }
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
            Filter::Year { op, value } => self.year(*op, *value),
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
            Filter::Lang(v) => format!("(cards.lang = {})", self.bind(v.clone())),
            // The mask columns are NOT NULL, so these are always 0 or 1.
            Filter::Format { legality, format } => {
                let masks = match legality {
                    Legality::Legal => "(cards.legal_formats | cards.restricted_formats)",
                    Legality::Banned => "cards.banned_formats",
                    Legality::Restricted => "cards.restricted_formats",
                };
                format!("(({masks} & {}) != 0)", self.bind(i64::from(*format)))
            }
            Filter::Is(flag) => is_flag(*flag),
        })
    }

    fn color(&mut self, field: ColorField, op: Op, value: ColorValue) -> String {
        let col = match field {
            ColorField::Colors => "cards.colors",
            ColorField::Identity => "cards.color_identity",
        };
        // Masks with zero or one bit set: 0, W, U, B, R, G.
        const MONO: &str = "(0, 1, 2, 4, 8, 16)";
        let mask = match value {
            ColorValue::Multicolor => {
                return match op {
                    Op::Ne => format!("({col} IN {MONO})"),
                    _ => format!("({col} NOT IN {MONO})"),
                };
            }
            ColorValue::Mask(m) => m,
        };
        let op = match (op, field) {
            // `c:c` means colorless, not "superset of nothing".
            (Op::Colon, ColorField::Colors) if mask == 0 => Op::Eq,
            (Op::Colon, ColorField::Colors) => Op::Ge,
            (Op::Colon, ColorField::Identity) => Op::Le,
            (op, _) => op,
        };
        let outside = i64::from(color::ALL & !mask);
        let mask = i64::from(mask);
        match op {
            Op::Eq => format!("({col} = {})", self.bind(mask)),
            Op::Ne => format!("({col} != {})", self.bind(mask)),
            Op::Ge => {
                let m = self.bind(mask);
                format!("(({col} & {m}) = {m})")
            }
            Op::Gt => {
                let m = self.bind(mask);
                format!("(({col} & {m}) = {m} AND {col} != {m})")
            }
            Op::Le => format!("(({col} & {}) = 0)", self.bind(outside)),
            Op::Lt => {
                let o = self.bind(outside);
                let m = self.bind(mask);
                format!("(({col} & {o}) = 0 AND {col} != {m})")
            }
            Op::Colon => unreachable!(),
        }
    }

    fn number(&mut self, field: NumField, op: Op, value: f64) -> String {
        let p = self.bind(value);
        let cmp = cmp_sql(op);
        let stat = |col: &str| format!("({} AND CAST({col} AS REAL) {cmp} {p})", numeric_text(col));
        match field {
            NumField::Cmc => format!("(cards.cmc {cmp} {p})"),
            NumField::Usd => format!("(CASE WHEN cards.usd {cmp} {p} THEN 1 ELSE 0 END)"),
            NumField::Eur => format!("(CASE WHEN cards.eur {cmp} {p} THEN 1 ELSE 0 END)"),
            NumField::Tix => format!("(CASE WHEN cards.tix {cmp} {p} THEN 1 ELSE 0 END)"),
            NumField::Power | NumField::Toughness | NumField::Loyalty | NumField::Defense => {
                let name = match field {
                    NumField::Power => "power",
                    NumField::Toughness => "toughness",
                    NumField::Loyalty => "loyalty",
                    _ => "defense",
                };
                // Multi-faced cards may only have stats on their faces; match either face.
                format!(
                    "((CASE WHEN {} THEN 1 ELSE 0 END) OR cards.id IN (SELECT card_id FROM card_faces WHERE {}))",
                    stat(&format!("cards.{name}")),
                    stat(&format!("card_faces.{name}")),
                )
            }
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
}

/// Rough relative cost of evaluating `e` on one row.
fn cost(e: &Expr) -> u8 {
    match e {
        Expr::And(xs) | Expr::Or(xs) => xs.iter().map(cost).max().unwrap_or(0),
        Expr::Not(x) => cost(x),
        Expr::Filter(f) => match f {
            Filter::Text {
                field: TextField::Oracle,
                value,
            } if value.contains('~') => 4,
            Filter::Text {
                field: TextField::Oracle,
                ..
            } => 3,
            Filter::Text { .. } => 2,
            Filter::Number {
                field: NumField::Power | NumField::Toughness | NumField::Loyalty | NumField::Defense,
                ..
            } => 2,
            Filter::Is(IsFlag::Commander | IsFlag::Permanent | IsFlag::Vanilla) => 2,
            Filter::Keyword(_) => 3,
            // Integer and short-column tests, including the legality masks.
            _ => 1,
        },
    }
}

fn is_flag(flag: IsFlag) -> String {
    let s = match flag {
        IsFlag::Dfc => "(cards.layout IN ('transform', 'modal_dfc', 'meld', 'double_faced_token'))",
        IsFlag::Mdfc => "(cards.layout = 'modal_dfc')",
        IsFlag::Transform => "(cards.layout = 'transform')",
        IsFlag::Meld => "(cards.layout = 'meld')",
        IsFlag::Split => "(cards.layout = 'split')",
        IsFlag::Flip => "(cards.layout = 'flip')",
        IsFlag::Adventure => "(cards.layout = 'adventure')",
        IsFlag::Digital => "(cards.digital != 0)",
        IsFlag::Commander => {
            return format!(
                "(CASE WHEN cards.type_line LIKE '%Legendary%' AND {FRONT_TYPE} LIKE '%Legendary%' \
                 AND ({FRONT_TYPE} LIKE '%Creature%' OR {FRONT_TYPE} LIKE '%Background%') THEN 1 \
                 WHEN cards.oracle_text LIKE '%can be your commander%' THEN 1 ELSE 0 END)"
            );
        }
        IsFlag::Permanent => {
            "(CASE WHEN cards.type_line NOT LIKE '%Instant%' AND cards.type_line NOT LIKE '%Sorcery%' \
             AND (cards.type_line LIKE '%Artifact%' OR cards.type_line LIKE '%Creature%' \
             OR cards.type_line LIKE '%Enchantment%' OR cards.type_line LIKE '%Land%' \
             OR cards.type_line LIKE '%Planeswalker%' OR cards.type_line LIKE '%Battle%') THEN 1 ELSE 0 END)"
        }
        IsFlag::Vanilla => {
            "(CASE WHEN cards.type_line LIKE '%Creature%' AND coalesce(cards.oracle_text, '') = '' THEN 1 ELSE 0 END)"
        }
    };
    s.to_string()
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
    }

    #[test]
    fn include_extras_is_lifted_out() {
        let c = compile(&parse("include:extras").unwrap());
        assert!(c.include_extras);
        assert!(c.sql.is_none());
        let c = compile(&parse("bolt or -include:extras").unwrap());
        assert!(c.include_extras);
        assert_eq!(c.sql.as_deref(), Some("(instr(cards.name_folded, ?1) > 0)"));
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
        assert_eq!(c.params[1], Value::Text("%elf%".into()));
        assert_eq!(c.params[2], Value::Text("%draw%".into()));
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
}

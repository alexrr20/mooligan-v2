//! Custom SQL functions used by compiled search queries (regex matching,
//! mana-cost comparisons, …). [`register`] runs on every connection opened
//! through [`crate::db`], so compiled SQL may call them freely.
//!
//! All are deterministic and return 0/1 (or text) and never fail on odd
//! data: a NULL text argument simply doesn't match. Arguments that are the
//! same for every row (patterns, query costs) are parsed once per statement
//! and cached with SQLite's auxiliary data, which SQLite keeps for constant
//! arguments, bound parameters included.
//!
//! | function | meaning |
//! |---|---|
//! | `sf_regex(pattern, text, name)` | Scryfall regex `pattern` ([`super::regex`]) matches `text`; with `~` in the pattern, self-references in `text` are normalized first ([`self_refs`]) |
//! | `sf_re(pattern, text)` | plain [`fancy_regex`] match (internal patterns) |
//! | `sf_selfref(text, name)` | `text` with the card's references to itself replaced by `~` |
//! | `sf_mana(cost, op, query)` | some face's mana cost compares to `query` (braced) with `op` ([`OP_CODES`]) as Scryfall's `m:` does |
//! | `sf_devotion(cost, mask, op, n)` | the front face's devotion to the colors in `mask` compares to `n` |
//! | `sf_frenchvanilla(text, keywords)` | every line of `text` is keyword abilities from the JSON `keywords` |

use std::sync::Arc;

use rusqlite::Connection;
use rusqlite::functions::{Context, FunctionFlags};
use rusqlite::types::ValueRef;

use crate::mana::ManaCost;

/// Comparison codes passed to `sf_mana` / `sf_devotion`, by position:
/// `=`, `!=`, `<`, `<=`, `>`, `>=`.
pub const OP_CODES: [&str; 6] = ["=", "!=", "<", "<=", ">", ">="];

/// Register every search SQL function on `conn`.
pub fn register(conn: &Connection) -> rusqlite::Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    conn.create_scalar_function("sf_regex", 3, flags, sf_regex)?;
    conn.create_scalar_function("sf_re", 2, flags, sf_re)?;
    conn.create_scalar_function("sf_selfref", 2, flags, |ctx| {
        let (Some(text), Some(name)) = (text_arg(ctx, 0)?, text_arg(ctx, 1)?) else {
            return Ok(None);
        };
        Ok(Some(self_refs(text, name)))
    })?;
    conn.create_scalar_function("sf_mana", 3, flags, sf_mana)?;
    conn.create_scalar_function("sf_devotion", 4, flags, sf_devotion)?;
    conn.create_scalar_function("sf_frenchvanilla", 2, flags, |ctx| {
        let (Some(text), Some(keywords)) = (text_arg(ctx, 0)?, text_arg(ctx, 1)?) else {
            return Ok(false);
        };
        Ok(french_vanilla(text, keywords))
    })?;
    Ok(())
}

/// Argument `i` as text; `None` for NULL (and for non-text values).
fn text_arg<'a>(ctx: &'a Context<'_>, i: usize) -> rusqlite::Result<Option<&'a str>> {
    match ctx.get_raw(i) {
        ValueRef::Text(t) => std::str::from_utf8(t)
            .map(Some)
            .map_err(|e| rusqlite::Error::UserFunctionError(e.into())),
        _ => Ok(None),
    }
}

fn aux_text(v: ValueRef<'_>) -> Result<String, String> {
    match v {
        ValueRef::Text(t) => Ok(String::from_utf8_lossy(t).into_owned()),
        _ => Err("expected a text argument".to_string()),
    }
}

/// `sf_regex(pattern, text, name)`.
fn sf_regex(ctx: &Context<'_>) -> rusqlite::Result<bool> {
    // (regex, whether `~` needs self-reference normalization)
    let re: Arc<(fancy_regex::Regex, bool)> = ctx.get_or_create_aux(0, |v| {
        let pattern = aux_text(v)?;
        let tilde = pattern.contains('~');
        // With `~`, the text is normalized so that every self-reference
        // reads `~`; the pattern's `~` then only has to match that.
        let re = super::regex::build(&pattern, Some("~"))?;
        Ok::<_, String>((re, tilde))
    })?;
    let Some(text) = text_arg(ctx, 1)? else {
        return Ok(false);
    };
    let (re, tilde) = &*re;
    let matched = if *tilde {
        let name = text_arg(ctx, 2)?.unwrap_or("");
        re.is_match(&self_refs(text, name))
    } else {
        re.is_match(text)
    };
    // A pattern that blows the backtracking limit on one card just doesn't match it.
    Ok(matched.unwrap_or(false))
}

/// `sf_re(pattern, text)`: a plain fancy-regex, for patterns written in the
/// compiler (never user input).
fn sf_re(ctx: &Context<'_>) -> rusqlite::Result<bool> {
    let re: Arc<fancy_regex::Regex> = ctx.get_or_create_aux(0, |v| {
        fancy_regex::Regex::new(&aux_text(v)?).map_err(|e| e.to_string())
    })?;
    let Some(text) = text_arg(ctx, 1)? else {
        return Ok(false);
    };
    Ok(re.is_match(text).unwrap_or(false))
}

/// Words that, after "this", make Oracle text refer to the card itself
/// ("When this creature enters", "This spell can't be countered").
/// Verified against Scryfall: `o:"~ …"` matches these; it does not match
/// "this planeswalker" or "this Room".
const SELF_NOUNS: &[&str] = &[
    "spell",
    "creature",
    "land",
    "artifact",
    "enchantment",
    "permanent",
    "card",
    "aura",
    "equipment",
    "vehicle",
    "saga",
    "class",
    "case",
    "spacecraft",
    "siege",
    "attraction",
];

/// `text` with the card's references to itself replaced by `~`: its full
/// name, a legendary short name (the part before the first comma, as in
/// "Whenever Alesha attacks"), and "this spell" / "this creature" / ….
///
/// Multi-faced cards join their faces' texts with `"\n//\n"` and names with
/// `" // "`; each face's text is matched against that face's name.
pub fn self_refs(text: &str, name: &str) -> String {
    let names: Vec<&str> = name.split(" // ").collect();
    let texts: Vec<&str> = text.split("\n//\n").collect();
    let mut out = String::with_capacity(text.len());
    for (i, t) in texts.iter().enumerate() {
        if i > 0 {
            out.push_str("\n//\n");
        }
        let face_name = if names.len() == texts.len() {
            names[i]
        } else {
            name
        };
        out.push_str(&face_self_refs(t, face_name));
    }
    out
}

fn face_self_refs(text: &str, name: &str) -> String {
    let mut s = if name.is_empty() {
        text.to_string()
    } else {
        text.replace(name, "~")
    };
    if let Some((short, _)) = name.split_once(", ")
        && short.chars().count() >= 3
    {
        s = s.replace(short, "~");
    }
    replace_this_nouns(&s)
}

/// Replace "this <noun>" / "This <noun>" (whole words, noun case-insensitive)
/// with `~`.
fn replace_this_nouns(s: &str) -> String {
    if !s.contains("this ") && !s.contains("This ") {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let mut copied = 0;
    while i + 5 <= bytes.len() {
        let at_word_start = i == 0 || !(bytes[i - 1] as char).is_alphanumeric();
        if at_word_start && (&bytes[i..i + 5] == b"this " || &bytes[i..i + 5] == b"This ") {
            let rest = &s[i + 5..];
            let word_len = rest.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
            let word = &rest[..word_len];
            if SELF_NOUNS.iter().any(|n| n.eq_ignore_ascii_case(word)) {
                out.push_str(&s[copied..i]);
                out.push('~');
                i += 5 + word_len;
                copied = i;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&s[copied..]);
    out
}

/// One parsed comparison operator code.
fn op_code(code: i64) -> Option<usize> {
    usize::try_from(code).ok().filter(|c| *c < OP_CODES.len())
}

/// `sf_mana(cost, op, query)`: Scryfall's `m:` comparison, per face. A
/// cost is greater than another if it has all the same symbols and more,
/// smaller if it has only a subset; generic mana compares numerically
/// (`{3}` contains `{2}`). Faces without a mana cost never match, so lands
/// don't match `m<=…`. `!=` is the complement of `=` among cards with a cost.
fn sf_mana(ctx: &Context<'_>) -> rusqlite::Result<bool> {
    let query: Arc<ManaCost> =
        ctx.get_or_create_aux(2, |v| Ok::<_, String>(ManaCost::parse_cost(&aux_text(v)?)))?;
    let Some(cost) = text_arg(ctx, 0)? else {
        return Ok(false);
    };
    let Some(op) = op_code(ctx.get::<i64>(1)?) else {
        return Ok(false);
    };
    let mut any_face = false;
    let mut equal = false;
    for face in cost.split(" // ") {
        if face.trim().is_empty() {
            continue;
        }
        any_face = true;
        let c = ManaCost::parse_cost(face);
        let hit = match OP_CODES[op] {
            "=" | "!=" => c == *query,
            "<" => c.is_subset_of(&query) && c != *query,
            "<=" => c.is_subset_of(&query),
            ">" => query.is_subset_of(&c) && c != *query,
            _ => query.is_subset_of(&c),
        };
        if hit {
            equal = true;
            if OP_CODES[op] != "!=" {
                return Ok(true);
            }
        }
    }
    Ok(OP_CODES[op] == "!=" && any_face && !equal)
}

/// Bitmask of the colors (WUBRG as in [`crate::model::color`]) in one
/// mana symbol's contents (`W`, `W/U`, `2/G`, `G/W/P`).
fn symbol_colors(inner: &str) -> u8 {
    use crate::model::color::{B, G, R, U, W};
    inner.split('/').fold(0, |m, part| {
        m | match part.trim() {
            "W" | "w" => W,
            "U" | "u" => U,
            "B" | "b" => B,
            "R" | "r" => R,
            "G" | "g" => G,
            _ => 0,
        }
    })
}

/// Devotion of the front face's cost to the colors in `mask`. With
/// `per_color`, each symbol counts once per color of `mask` it has (a
/// hybrid `{U/B}` adds 2 to devotion to blue and black); otherwise once if
/// it has any. Scryfall uses the first for `=`/`!=`/`<`/`<=` and the second
/// for `:`/`>=`/`>` (verified: `devotion={u/b}{u/b}{u/b}` finds {U}{B}{B}
/// but not {U/B}{U/B}{U/B}, which `devotion:{u/b}{u/b}{u/b}` finds, while
/// that doesn't find {U/B}{U/B}).
pub fn devotion(cost: &str, mask: u8, per_color: bool) -> i64 {
    let front = cost.split(" // ").next().unwrap_or("");
    let mut n = 0;
    let mut rest = front;
    while let Some(start) = rest.find('{') {
        let Some(len) = rest[start..].find('}') else {
            break;
        };
        let hit = symbol_colors(&rest[start + 1..start + len]) & mask;
        n += if per_color {
            i64::from(hit.count_ones())
        } else {
            i64::from(hit != 0)
        };
        rest = &rest[start + len + 1..];
    }
    n
}

/// `sf_devotion(cost, mask, op, n)`.
fn sf_devotion(ctx: &Context<'_>) -> rusqlite::Result<bool> {
    let Some(cost) = text_arg(ctx, 0)? else {
        return Ok(false);
    };
    let mask = u8::try_from(ctx.get::<i64>(1)? & 0xff).unwrap_or(0);
    let Some(op) = op_code(ctx.get::<i64>(2)?) else {
        return Ok(false);
    };
    let n: i64 = ctx.get(3)?;
    let per_color = matches!(OP_CODES[op], "=" | "!=" | "<" | "<=");
    let d = devotion(cost, mask, per_color);
    Ok(match OP_CODES[op] {
        "=" => d == n,
        "!=" => d != n,
        "<" => d < n,
        "<=" => d <= n,
        ">" => d > n,
        _ => d >= n,
    })
}

/// Whether every non-empty line of `text` (Oracle text without reminder
/// text) is keyword abilities: it starts with one of `keywords` (a JSON
/// array), followed by nothing, a mana cost (`Echo {1}{G}`), an em dash and
/// a cost (`Escape—{3}{R}{G}, Exile …`), or a comma and more of the line
/// ("Flying, protection from red"). Keywords with a number ("Rampage 3")
/// or other words ("Protection from white" on its own line) don't count,
/// which is what Scryfall's `is:frenchvanilla` does.
pub fn french_vanilla(text: &str, keywords: &str) -> bool {
    let Ok(keywords) = serde_json::from_str::<Vec<String>>(keywords) else {
        return false;
    };
    if keywords.is_empty() || text.trim().is_empty() {
        return false;
    }
    let keywords: Vec<String> = keywords.iter().map(|k| k.to_lowercase()).collect();
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .all(|line| {
            let lower = line.to_lowercase();
            keywords
                .iter()
                .any(|k| lower.strip_prefix(k.as_str()).is_some_and(keyword_rest_ok))
        })
}

fn keyword_rest_ok(rest: &str) -> bool {
    if rest.is_empty() || rest.starts_with('—') || rest.starts_with(", ") {
        return true;
    }
    let Some(mut r) = rest.strip_prefix(' ') else {
        return false;
    };
    if !r.starts_with('{') {
        return false;
    }
    while let Some(after) = r.strip_prefix('{') {
        let Some(end) = after.find('}') else {
            return false;
        };
        r = &after[end + 1..];
    }
    r.is_empty() || r.starts_with(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_references() {
        assert_eq!(
            self_refs("Lightning Bolt deals 3 damage.", "Lightning Bolt"),
            "~ deals 3 damage."
        );
        assert_eq!(
            self_refs(
                "When this creature enters, draw a card.",
                "Llanowar Visionary"
            ),
            "When ~ enters, draw a card."
        );
        assert_eq!(
            self_refs("This spell can't be countered.", "Carnage Tyrant"),
            "~ can't be countered."
        );
        assert_eq!(
            self_refs(
                "Whenever Alesha attacks, pay.",
                "Alesha, Who Smiles at Death"
            ),
            "Whenever ~ attacks, pay."
        );
        // Each face uses its own name.
        assert_eq!(
            self_refs("Fire deals 2 damage.\n//\nIce taps.", "Fire // Ice"),
            "~ deals 2 damage.\n//\n~ taps."
        );
        // Not every "this …" is the card.
        assert_eq!(
            self_refs("Exile this planeswalker. Discard this turn.", "X"),
            "Exile this planeswalker. Discard this turn."
        );
        assert_eq!(self_refs("Sacrifice thisland.", "X"), "Sacrifice thisland.");
        assert_eq!(self_refs("Return this card.", "X"), "Return ~.");
    }

    #[test]
    fn devotion_counts_symbols() {
        use crate::model::color::{B, G, U, W};
        assert_eq!(devotion("{5}{U}{U}{U}", U | B, false), 3);
        assert_eq!(devotion("{U}{B}{B}", U | B, false), 3);
        assert_eq!(devotion("{1}{G/W}{G/W}{G/W}", G, false), 3);
        assert_eq!(devotion("{1}{G/W}{G/W}{G/W}", W, false), 3);
        assert_eq!(devotion("{1}{U/B}{U/B}{U/B}", U | B, true), 6);
        assert_eq!(devotion("{1}{U/B}{U/B}{U/B}", U | B, false), 3);
        assert_eq!(devotion("{2}{G}{G}", B, false), 0);
        assert_eq!(devotion("{3}{G/P}", G, false), 1);
        // Front face only.
        assert_eq!(devotion("{G} // {U}{U}", U, false), 0);
    }

    #[test]
    fn french_vanilla_lines() {
        let kw = |k: &[&str]| serde_json::to_string(k).unwrap();
        assert!(french_vanilla(
            "Flying, vigilance",
            &kw(&["Flying", "Vigilance"])
        ));
        assert!(french_vanilla(
            "Flying, protection from red",
            &kw(&["Flying", "Protection"])
        ));
        assert!(french_vanilla(
            "Lifelink\nMorph {2}{W}{B}{G}",
            &kw(&["Lifelink", "Morph"])
        ));
        assert!(french_vanilla(
            "Cumulative upkeep—Put a -1/-1 counter on this creature.",
            &kw(&["Cumulative upkeep"])
        ));
        assert!(!french_vanilla("Rampage 3", &kw(&["Rampage"])));
        assert!(!french_vanilla(
            "Protection from white",
            &kw(&["Protection"])
        ));
        assert!(!french_vanilla(
            "Flying\nWhen this creature enters, draw a card.",
            &kw(&["Flying"])
        ));
        assert!(!french_vanilla("", &kw(&["Flying"])));
        assert!(!french_vanilla("Flying", "[]"));
    }

    fn eval_bool(conn: &Connection, sql: &str) -> bool {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn mana_comparisons() {
        let conn = Connection::open_in_memory().unwrap();
        register(&conn).unwrap();
        let op = |o: &str| OP_CODES.iter().position(|x| *x == o).unwrap();
        let m = |cost: &str, o: &str, q: &str| {
            let q = ManaCost::parse_query(q).unwrap().to_braced();
            eval_bool(
                &conn,
                &format!("SELECT sf_mana('{cost}', {}, '{q}')", op(o)),
            )
        };
        // `:` / `>=`: contains at least; generic compares numerically.
        assert!(m("{2}{G}{G}", ">=", "1"));
        assert!(m("{2}{G}{G}", ">=", "G"));
        assert!(!m("{3}{R}", ">=", "4"));
        assert!(m("{3}{W}{W}", ">=", "3"));
        // Hybrid and Phyrexian symbols are their own symbols.
        assert!(!m("{W/U}", ">=", "W"));
        assert!(!m("{3}{G/P}", ">=", "G"));
        assert!(m("{3}{G/P}", ">=", "{G/P}"));
        // Strict comparisons.
        assert!(m("{2}{G}{G}", ">", "2G"));
        assert!(!m("{2}{G}{G}", ">", "2GG"));
        assert!(m("{4}{R}{R}", "<", "4RRR"));
        assert!(m("{4}{G}{G}", "<", "5GG"));
        assert!(m("{R}", "<", "RR"));
        assert!(m("{1}{G}", "<=", "1G"));
        assert!(m("{U}{U}", "=", "UU"));
        assert!(!m("{U}{U}", "!=", "UU"));
        assert!(m("{U}{U}{U}", "!=", "UU"));
        // Faces are compared separately.
        assert!(m("{1}{R} // {1}{U}", "=", "1R"));
        assert!(m("{1}{R} // {1}{U}", ">=", "1U"));
        assert!(!m("{1}{R} // {1}{U}", ">=", "{1}{R}{1}{U}"));
        // No cost never matches.
        assert!(!m("", "<=", "5"));
        assert!(!m("", "!=", "5"));
    }
}

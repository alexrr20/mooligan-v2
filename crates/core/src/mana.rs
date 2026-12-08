//! Mana costs as symbol multisets, shared by query parsing (`m:2WW`,
//! `devotion:{u/b}`) and the SQL functions that compare them against
//! `cards.mana_cost`.
//!
//! Symbols are stored canonically: uppercase, without braces, hybrid colors in
//! Scryfall's printed order (`W/U`, `G/W`, `B/G/P`, …). Plain numbers
//! (`{2}`, `{10}`) are summed into [`ManaCost::generic`] instead.

use std::collections::BTreeMap;

/// A multiset of mana symbols.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ManaCost {
    /// Sum of the numeric symbols: `{2}{W}` has `generic == 2`.
    pub generic: u32,
    /// Every other symbol (canonical form) and how many times it appears.
    pub symbols: BTreeMap<String, u32>,
}

/// Colors in WUBRG order, for hybrid normalization.
const COLORS: [&str; 5] = ["W", "U", "B", "R", "G"];

/// Two-color hybrids as printed: each color with its next and its
/// next-but-one in WUBRG order (`W/U`, `W/B`, `U/B`, `U/R`, …, `G/W`, `G/U`).
fn ordered_pair(a: usize, b: usize) -> (usize, usize) {
    // The printed order puts first the color from which the other is 1 or 2
    // steps clockwise.
    if (b + 5 - a) % 5 <= 2 { (a, b) } else { (b, a) }
}

impl ManaCost {
    /// Parse a cost from a query. Outside braces, digits form a generic
    /// amount and single letters are symbols (`2WW`, `{2/G}{2/G}`, `rg`);
    /// split symbols must be braced. Case-insensitive.
    pub fn parse_query(s: &str) -> Result<ManaCost, String> {
        let mut cost = ManaCost::default();
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '{' => {
                    let mut inner = String::new();
                    loop {
                        match chars.next() {
                            Some('}') => break,
                            Some(c) => inner.push(c),
                            None => return Err(format!("unclosed '{{' in mana cost {s:?}")),
                        }
                    }
                    // Card symbols that aren't mana: tap, untap, energy, …
                    let upper = inner.trim().to_uppercase();
                    if matches!(
                        upper.as_str(),
                        "T" | "Q" | "E" | "A" | "TK" | "PW" | "CHAOS"
                    ) {
                        return Err(format!("{{{upper}}} isn't a mana symbol"));
                    }
                    cost.add_symbol(&inner)
                        .map_err(|e| format!("{e} in mana cost {s:?}"))?;
                }
                '0'..='9' => {
                    let mut n = c.to_digit(10).unwrap_or(0);
                    while let Some(d) = chars.peek().and_then(|c| c.to_digit(10)) {
                        n = n.saturating_mul(10).saturating_add(d);
                        chars.next();
                    }
                    cost.generic = cost.generic.saturating_add(n);
                }
                c if c.is_ascii_alphabetic() => {
                    let sym = c.to_ascii_uppercase();
                    if !"WUBRGCXYZS".contains(sym) {
                        return Err(format!("unknown mana symbol {c:?} in mana cost {s:?}"));
                    }
                    *cost.symbols.entry(sym.to_string()).or_insert(0) += 1;
                }
                c => return Err(format!("unexpected {c:?} in mana cost {s:?}")),
            }
        }
        if cost.is_empty() {
            return Err("empty mana cost".into());
        }
        Ok(cost)
    }

    /// Parse a catalog `mana_cost` (`{2}{W}{W}`). Text outside braces, such
    /// as the `" // "` joining faces, is ignored, so a multi-faced card's cost
    /// is the sum of its faces'. Unknown symbols are kept as written.
    pub fn parse_cost(s: &str) -> ManaCost {
        let mut cost = ManaCost::default();
        let mut rest = s;
        while let Some(start) = rest.find('{') {
            let Some(len) = rest[start..].find('}') else {
                break;
            };
            let inner = &rest[start + 1..start + len];
            if cost.add_symbol(inner).is_err() {
                *cost.symbols.entry(inner.to_uppercase()).or_insert(0) += 1;
            }
            rest = &rest[start + len + 1..];
        }
        cost
    }

    /// Add one braced symbol's contents (`"2"`, `"w/u"`, `"G/W/P"`).
    fn add_symbol(&mut self, inner: &str) -> Result<(), String> {
        let inner = inner.trim();
        if !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_digit()) {
            let n: u32 = inner.parse().unwrap_or(u32::MAX);
            self.generic = self.generic.saturating_add(n);
            return Ok(());
        }
        let sym =
            canonical_symbol(inner).ok_or_else(|| format!("unknown mana symbol {{{inner}}}"))?;
        *self.symbols.entry(sym).or_insert(0) += 1;
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.generic == 0 && self.symbols.is_empty()
    }

    /// Every symbol of `self` appears in `other` at least as often, and
    /// `other`'s generic amount is at least `self`'s.
    pub fn is_subset_of(&self, other: &ManaCost) -> bool {
        self.generic <= other.generic
            && self
                .symbols
                .iter()
                .all(|(s, n)| other.symbols.get(s).is_some_and(|m| m >= n))
    }

    /// Canonical braced text (`{2}{W}{W}`), generic first.
    pub fn to_braced(&self) -> String {
        let mut out = String::new();
        if self.generic > 0 {
            out.push_str(&format!("{{{}}}", self.generic));
        }
        for (s, n) in &self.symbols {
            for _ in 0..*n {
                out.push('{');
                out.push_str(s);
                out.push('}');
            }
        }
        out
    }
}

/// Canonical form of a non-numeric symbol, or `None` if it isn't one.
fn canonical_symbol(inner: &str) -> Option<String> {
    let upper = inner.to_uppercase();
    let parts: Vec<&str> = upper.split('/').collect();
    let color = |p: &str| COLORS.iter().position(|c| *c == p);
    let single = |p: &str| {
        matches!(
            p,
            "W" | "U"
                | "B"
                | "R"
                | "G"
                | "C"
                | "X"
                | "Y"
                | "Z"
                | "S"
                | "P"
                | "E"
                | "T"
                | "Q"
                | "A"
                | "L"
                | "D"
                | "H"
                | "½"
                | "∞"
                | "TK"
                | "PW"
                | "CHAOS"
        ) || p.starts_with('H') && p.len() == 2 && color(&p[1..]).is_some()
    };
    match parts.as_slice() {
        [p] if single(p) => Some(upper),
        // Phyrexian: {W/P}.
        [c, "P"] if color(c).is_some() || *c == "C" => Some(upper),
        // Two-color hybrid, optionally Phyrexian: {W/U}, {G/W/P}.
        [a, b] | [a, b, "P"] if color(a).is_some() && color(b).is_some() && a != b => {
            let (x, y) = ordered_pair(color(a)?, color(b)?);
            let mut s = format!("{}/{}", COLORS[x], COLORS[y]);
            if parts.len() == 3 {
                s.push_str("/P");
            }
            Some(s)
        }
        // {2/W}, {C/W}.
        [n, c] if (*n == "2" || *n == "C") && color(c).is_some() => Some(upper),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn syms(c: &ManaCost) -> Vec<(String, u32)> {
        c.symbols.iter().map(|(s, n)| (s.clone(), *n)).collect()
    }

    #[test]
    fn query_shorthand_and_braces() {
        let c = ManaCost::parse_query("2WW").unwrap();
        assert_eq!(c.generic, 2);
        assert_eq!(syms(&c), [("W".into(), 2)]);
        assert_eq!(
            ManaCost::parse_query("{G}{u}").unwrap(),
            ManaCost::parse_query("gU").unwrap()
        );
        let c = ManaCost::parse_query("{R/P}{2/g}{b/u}{w/g/p}10").unwrap();
        assert_eq!(c.generic, 10);
        assert_eq!(
            syms(&c),
            [
                ("2/G".into(), 1),
                ("G/W/P".into(), 1),
                ("R/P".into(), 1),
                ("U/B".into(), 1)
            ]
        );
        assert!(ManaCost::parse_query("").is_err());
        assert!(ManaCost::parse_query("{W").is_err());
        assert!(ManaCost::parse_query("Q2").is_err());
        assert!(ManaCost::parse_query("{W/W}").is_err());
        assert!(ManaCost::parse_query("W/U").is_err());
        assert!(ManaCost::parse_query("{Q}").is_err());
        assert!(ManaCost::parse_query("{t}").is_err());
        assert!(ManaCost::parse_cost("{T}").symbols.contains_key("T"));
    }

    #[test]
    fn hybrid_order_matches_printing() {
        for (input, want) in [
            ("{u/w}", "W/U"),
            ("{w/b}", "W/B"),
            ("{b/u}", "U/B"),
            ("{w/g}", "G/W"),
            ("{u/g}", "G/U"),
            ("{r/b}", "B/R"),
            ("{g/b}", "B/G"),
        ] {
            let c = ManaCost::parse_query(input).unwrap();
            assert_eq!(syms(&c), [(want.into(), 1)], "{input}");
        }
    }

    #[test]
    fn catalog_costs() {
        let c = ManaCost::parse_cost("{2}{W}{W}");
        assert_eq!((c.generic, syms(&c)), (2, vec![("W".into(), 2)]));
        let c = ManaCost::parse_cost("{1}{R} // {1}{U}");
        assert_eq!(c.generic, 2);
        assert_eq!(syms(&c), [("R".into(), 1), ("U".into(), 1)]);
        assert!(ManaCost::parse_cost("").is_empty());
        assert_eq!(ManaCost::parse_cost("{X}{X}{G}").to_braced(), "{G}{X}{X}");
    }

    #[test]
    fn subsets() {
        let q = ManaCost::parse_query("WU").unwrap();
        assert!(q.is_subset_of(&ManaCost::parse_cost("{3}{W}{U}")));
        assert!(!q.is_subset_of(&ManaCost::parse_cost("{3}{W}")));
        let g = ManaCost::parse_query("3").unwrap();
        assert!(!g.is_subset_of(&ManaCost::parse_cost("{2}{W}")));
    }
}

//! Matching parsed lines to catalog printings, behind [`super::resolve`].
//!
//! For each distinct name, one indexed query fetches every printing whose
//! full name or front face folds to it (the candidates). Choosing among them:
//!
//! 0. **Scryfall id.** A line with one that's in the catalog needs no name.
//! 1. **Tier.** Real cards beat extras (tokens, art series, emblems, …), and
//!    full-name matches beat front-face matches; only the best tier present
//!    is considered.
//! 2. **Printing.** `(SET) number` naming a candidate picks it outright
//!    (this also picks between same-named cards, e.g. Unstable variants).
//! 3. **Card.** Otherwise the Oracle card: one printed in the named set,
//!    then one whose name is written exactly that way (folding drops
//!    punctuation, so "Lava Axe" and the playtest "Lava, Axe" collide),
//!    then one legal somewhere, then not a playtest card.
//! 4. **Printing of that card.** The preferred printing in the named set,
//!    else [`crate::search::default_printing`].

use std::collections::HashMap;
use std::rc::Rc;

use rusqlite::{Connection, OptionalExtension as _};

use super::{ParsedEntry, ParsedList, Resolved, ResolvedEntry, scryfall_set_code};
use crate::model::text;

/// One printing whose name matched.
#[derive(Debug, Clone)]
struct Candidate {
    id: String,
    oracle_id: String,
    name: String,
    set_code: String,
    set_name: String,
    collector_number: String,
    /// Matched on the full name, not only the front face.
    full_match: bool,
    extra: bool,
    /// Legal, banned or restricted somewhere: a real card, not a playtest
    /// or joke card.
    playable: bool,
    playtest: bool,
    is_default: bool,
    promo: bool,
}

pub(super) fn resolve(conn: &Connection, list: &ParsedList) -> rusqlite::Result<Resolved> {
    let mut r = Resolver {
        conn,
        by_name: HashMap::new(),
        defaults: HashMap::new(),
    };
    let mut out = Resolved::default();
    for entry in &list.entries {
        match r.entry(entry)? {
            Some(e) => out.entries.push(e),
            None => out.unresolved.push(entry.clone()),
        }
    }
    Ok(out)
}

struct Resolver<'c> {
    conn: &'c Connection,
    /// Candidates per name as written (lists repeat names across boards).
    by_name: HashMap<String, Rc<[Candidate]>>,
    /// `search::default_printing` per Oracle id.
    defaults: HashMap<String, Option<String>>,
}

impl Resolver<'_> {
    fn entry(&mut self, entry: &ParsedEntry) -> rusqlite::Result<Option<ResolvedEntry>> {
        if let Some(id) = &entry.scryfall_id
            && let Some((oracle_id, name)) = self.by_id(id)?
        {
            return Ok(Some(ResolvedEntry {
                entry: entry.clone(),
                card_id: id.clone(),
                oracle_id,
                name,
                printing_matched: true,
            }));
        }
        let cands = self.candidates(&entry.name)?;
        let pool = best_tier(&cands);
        if pool.is_empty() {
            return Ok(None);
        }
        let set = named_set(entry, &pool);
        let set = set.as_deref();
        let number = entry.collector_number.as_deref();
        let resolved = |c: &Candidate, printing_matched: bool| ResolvedEntry {
            entry: entry.clone(),
            card_id: c.id.clone(),
            oracle_id: c.oracle_id.clone(),
            name: c.name.clone(),
            printing_matched,
        };

        if let (Some(set), Some(number)) = (set, number) {
            let exact = pool
                .iter()
                .filter(|c| c.set_code == set && c.collector_number.eq_ignore_ascii_case(number))
                .max_by_key(|c| c.is_default);
            if let Some(c) = exact {
                return Ok(Some(resolved(c, true)));
            }
        }

        let oracle = pick_oracle(&pool, set, &loose(&entry.name));
        let printings: Vec<&Candidate> =
            pool.into_iter().filter(|c| c.oracle_id == oracle).collect();

        if let Some(set) = set {
            let in_set = printings
                .iter()
                .filter(|c| c.set_code == set)
                .max_by(|a, b| in_set_rank(a).cmp(&in_set_rank(b)).then(b.id.cmp(&a.id)));
            if let Some(c) = in_set {
                // Right set, but a number (or an id) that isn't in it: inexact.
                return Ok(Some(resolved(
                    c,
                    number.is_none() && entry.scryfall_id.is_none(),
                )));
            }
        }

        let default = self.default_printing(&oracle)?;
        let card = printings[0];
        let mut out = resolved(card, !entry.names_printing());
        if let Some(id) = default {
            out.card_id = id;
        }
        Ok(Some(out))
    }

    /// The Oracle id and name of a printing.
    fn by_id(&self, id: &str) -> rusqlite::Result<Option<(String, String)>> {
        self.conn
            .prepare_cached("SELECT coalesce(oracle_id, id), name FROM cards WHERE id = ?1")?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
    }

    /// Candidates for `name`. Alchemy's rebalanced `A-Name` falls back to
    /// `Name` when the catalog has no rebalanced card (paper catalogs).
    fn candidates(&mut self, name: &str) -> rusqlite::Result<Rc<[Candidate]>> {
        if let Some(c) = self.by_name.get(name) {
            return Ok(c.clone());
        }
        let mut found = self.lookup(name)?;
        if found.is_empty()
            && let Some(base) = strip_alchemy_prefix(name)
        {
            found = self.lookup(base)?;
        }
        let found: Rc<[Candidate]> = found.into();
        self.by_name.insert(name.to_string(), found.clone());
        Ok(found)
    }

    /// Printings whose full name or front face folds like `name`.
    ///
    /// `card_faces.name_folded` has no index, but a front face's folded
    /// name is always a prefix of its card's (`delverofsecrets` →
    /// `delverofsecretsinsectileaberration`), so a range scan on the
    /// `cards_name_folded` index finds the few cards to check faces of.
    fn lookup(&self, name: &str) -> rusqlite::Result<Vec<Candidate>> {
        let key = text::fold(name);
        if key.is_empty() {
            // Names with no letters or digits (`_____`): match as written.
            return self.query(
                "cards.name_folded = '' AND lower(cards.name) = lower(?1)",
                &[name.trim()],
            );
        }
        // Every string starting with `key` sorts below `key` + U+10FFFF.
        let upper = format!("{key}\u{10FFFF}");
        self.query(
            "cards.name_folded >= ?1 AND cards.name_folded < ?2
             AND (cards.name_folded = ?1 OR EXISTS (
                 SELECT 1 FROM card_faces f
                 WHERE f.card_id = cards.id AND f.face_index = 0 AND f.name_folded = ?1))",
            &[key.as_str(), upper.as_str()],
        )
    }

    fn query(&self, cond: &str, params: &[&str]) -> rusqlite::Result<Vec<Candidate>> {
        let sql = format!(
            "SELECT cards.id, coalesce(cards.oracle_id, cards.id), cards.name, cards.layout,
                    coalesce(cards.type_line, ''), cards.set_code, cards.collector_number,
                    cards.is_default, cards.promo,
                    (cards.legal_formats | cards.banned_formats | cards.restricted_formats) != 0,
                    cards.promo_types LIKE '%\"playtest\"%',
                    cards.name_folded = ?1 OR cards.name_folded = '', cards.set_name
             FROM cards WHERE {cond}"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params), |r| {
            let layout: String = r.get(3)?;
            let type_line: String = r.get(4)?;
            Ok(Candidate {
                id: r.get(0)?,
                oracle_id: r.get(1)?,
                name: r.get(2)?,
                extra: is_extra(&layout, &type_line),
                set_code: r.get(5)?,
                collector_number: r.get(6)?,
                is_default: r.get(7)?,
                promo: r.get(8)?,
                playable: r.get(9)?,
                playtest: r.get(10)?,
                full_match: r.get(11)?,
                set_name: r.get(12)?,
            })
        })?;
        rows.collect()
    }

    fn default_printing(&mut self, oracle_id: &str) -> rusqlite::Result<Option<String>> {
        if let Some(id) = self.defaults.get(oracle_id) {
            return Ok(id.clone());
        }
        let id = crate::search::default_printing(self.conn, oracle_id)?;
        self.defaults.insert(oracle_id.to_string(), id.clone());
        Ok(id)
    }
}

/// The code of the set an entry names: the one of that code or, if none of the
/// candidates is from it, the one of that name.
fn named_set(entry: &ParsedEntry, pool: &[&Candidate]) -> Option<String> {
    let code = entry.set_code.as_deref().map(scryfall_set_code);
    if code.is_some_and(|code| pool.iter().any(|c| c.set_code == code)) {
        return code.map(str::to_string);
    }
    let by_name = entry.set_name.as_deref().and_then(|name| {
        let name = text::fold(name);
        pool.iter().find(|c| text::fold(&c.set_name) == name)
    });
    match by_name {
        Some(c) => Some(c.set_code.clone()),
        None => code.map(str::to_string),
    }
}

/// The candidates in the best tier present: real cards over extras, then
/// full-name over front-face matches.
fn best_tier(cands: &[Candidate]) -> Vec<&Candidate> {
    let tier = |c: &Candidate| (!c.extra, c.full_match);
    let Some(best) = cands.iter().map(tier).max() else {
        return Vec::new();
    };
    cands.iter().filter(|c| tier(c) == best).collect()
}

/// The Oracle id to use among `pool` (non-empty); see the module docs.
/// Ties go to the smallest Oracle id, so results are stable.
fn pick_oracle(pool: &[&Candidate], set: Option<&str>, written: &str) -> String {
    let rank = |c: &Candidate| {
        let exact = loose(&c.name) == written || loose(front_face(&c.name)) == written;
        (
            set.is_some_and(|s| c.set_code == s),
            exact,
            c.playable,
            !c.playtest,
            c.is_default,
        )
    };
    let mut best = pool[0];
    for &c in &pool[1..] {
        let order = rank(c)
            .cmp(&rank(best))
            .then_with(|| best.oracle_id.cmp(&c.oracle_id));
        if order.is_gt() {
            best = c;
        }
    }
    best.oracle_id.clone()
}

/// Preference among one card's printings in a set, larger is better:
/// default language, not a promo, a plain number (not `123★`, `123s`), then
/// the lowest number (the regular frame; showcase and borderless
/// treatments are numbered after the main set).
fn in_set_rank(c: &Candidate) -> (bool, bool, bool, std::cmp::Reverse<u64>) {
    let digits: String = c
        .collector_number
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    let plain = !digits.is_empty() && digits.len() == c.collector_number.len();
    let n = digits.parse().unwrap_or(u64::MAX);
    (c.is_default, !c.promo, plain, std::cmp::Reverse(n))
}

/// Extras: what search hides by default and nobody puts in a deck by name.
fn is_extra(layout: &str, type_line: &str) -> bool {
    if matches!(
        layout,
        "token"
            | "double_faced_token"
            | "emblem"
            | "art_series"
            | "planar"
            | "scheme"
            | "vanguard"
            | "front_card"
    ) {
        return true;
    }
    // Supertypes and types, before the em dash.
    let types = type_line.split('—').next().unwrap_or("");
    types.trim() == "Card"
        || types.starts_with("Card ")
        || types
            .split_whitespace()
            .any(|w| w == "Token" || w == "Emblem")
}

/// The name of a card's front face (`Delver of Secrets // Insectile
/// Aberration` → `Delver of Secrets`).
pub(super) fn front_face(name: &str) -> &str {
    name.split(" // ").next().unwrap_or(name)
}

/// A light normalization to compare names as written: case and spacing
/// ignored, `’` = `'`, `Fire // Ice` = `Fire/Ice`, but other punctuation
/// kept (unlike [`text::fold`]).
fn loose(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars().flat_map(char::to_lowercase) {
        match c {
            c if c.is_whitespace() => {}
            '’' | '‘' => out.push('\''),
            '/' if out.ends_with('/') => {}
            c => out.push(c),
        }
    }
    out
}

/// `A-Name` → `Name` (Alchemy rebalanced cards on Arena).
fn strip_alchemy_prefix(name: &str) -> Option<&str> {
    let name = name.trim();
    let base = name
        .strip_prefix("A-")
        .or_else(|| name.strip_prefix("a-"))?
        .trim_start();
    (!base.is_empty()).then_some(base)
}

//! Offline card search using a subset of Scryfall's query syntax.
//!
//! Pipeline: [`lexer`] → [`parser`] ([`parse`]) → [`ast::Expr`] → `sql` (a
//! `WHERE` fragment with bound parameters) → [`search`] runs it.
//!
//! Supported: bare words / `"phrases"` (name contains), `!name` (exact, full or
//! face name), implicit AND, `or`, `and`, `( )`, `-` negation, and the keys
//! `t o a kw c id cmc pow tou loy def usd eur tix year r s cn lang f banned
//! restricted is not include` (plus their long aliases). Name matching is
//! case-, accent- and ligature-insensitive ([`crate::model::text::fold`]). Non-game layouts
//! (tokens, emblems, art series) are hidden unless `include:extras`.

pub mod ast;
mod lexer;
mod parser;
mod sql;

#[cfg(test)]
mod tests;

use rusqlite::Connection;

pub use ast::Expr;
pub use parser::{ParseError, parse};

use crate::model::CardSummary;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    /// The query is invalid; the error carries the byte range to highlight.
    #[error("invalid query: {0}")]
    Parse(#[from] ParseError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchOptions {
    /// Maximum number of results.
    pub limit: usize,
    /// `false`: one result per Oracle card (like Scryfall's default).
    /// `true`: every matching printing.
    pub all_prints: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            limit: 100,
            all_prints: false,
        }
    }
}

const COLUMNS: &str = "cards.id, cards.oracle_id, cards.name, cards.mana_cost, cards.type_line, \
                       cards.set_code, cards.collector_number, cards.rarity, card_images.normal";

/// Run `query` against the local catalog. A blank query returns no results.
pub fn search(
    conn: &Connection,
    query: &str,
    opts: &SearchOptions,
) -> Result<Vec<CardSummary>, Error> {
    if query.trim().is_empty() || opts.limit == 0 {
        return Ok(Vec::new());
    }
    let (sql, params) = build_query(&parse(query)?, opts);
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(params), |r| {
        Ok(CardSummary {
            id: r.get(0)?,
            oracle_id: r.get(1)?,
            name: r.get(2)?,
            mana_cost: r.get(3)?,
            type_line: r.get(4)?,
            set_code: r.get(5)?,
            collector_number: r.get(6)?,
            rarity: r.get(7)?,
            image_normal: r.get(8)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Full SQL statement and its parameters for `expr`.
fn build_query(expr: &Expr, opts: &SearchOptions) -> (String, Vec<rusqlite::types::Value>) {
    let compiled = sql::compile(expr);

    let mut conds = Vec::new();
    if !compiled.include_extras {
        conds.push(sql::DEFAULT_FILTER.to_string());
    }
    conds.extend(compiled.sql);
    let where_clause = if conds.is_empty() {
        "1".to_string()
    } else {
        conds.join(" AND ")
    };

    let mut params = compiled.params;
    params.push(i64::try_from(opts.limit).unwrap_or(i64::MAX).into());
    let limit = format!("?{}", params.len());

    // Both shapes pick the page of ids from narrow rows first, then join back
    // to `cards` (and `card_images`, which may have no row) for the wide
    // columns of just those rows.
    let page = if opts.all_prints {
        format!(
            "SELECT cards.id AS pick, cards.name AS name, cards.released_at AS released_at \
             FROM cards WHERE {where_clause} \
             ORDER BY name COLLATE NOCASE, released_at DESC, pick LIMIT {limit}"
        )
    } else {
        // One row per Oracle card. Among the *matching* printings prefer paper,
        // then the most recent. Uses SQLite's documented bare-column rule: with a
        // single max() aggregate, the other columns come from the max row. This
        // measured ~2x faster than row_number() OVER (PARTITION BY …) on 120k rows.
        format!(
            "SELECT cards.id AS pick, cards.name AS name, cards.released_at AS released_at, \
                    max((cards.digital = 0) || cards.released_at || cards.id) \
             FROM cards WHERE {where_clause} \
             GROUP BY coalesce(cards.oracle_id, cards.id) \
             ORDER BY name COLLATE NOCASE, released_at DESC, pick LIMIT {limit}"
        )
    };
    let sql = format!(
        "SELECT {COLUMNS} FROM ({page}) AS page JOIN cards ON cards.id = page.pick \
         LEFT JOIN card_images ON card_images.card_id = page.pick \
         ORDER BY page.name COLLATE NOCASE, page.released_at DESC, page.pick"
    );

    (sql, params)
}

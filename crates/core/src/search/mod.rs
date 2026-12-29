//! Offline card search using a subset of Scryfall's query syntax.
//!
//! Pipeline: [`lexer`] → [`parser`] ([`parse`]) → [`ast::Expr`] → `sql` (a
//! `WHERE` fragment with bound parameters) → [`search`] runs it.
//!
//! Supports Scryfall's full search syntax (see its syntax guide), with the
//! semantics checked against Scryfall's API (notes in `sql`). Name matching
//! is case-, accent- and ligature-insensitive ([`crate::model::text::fold`]).
//! Like Scryfall, extras (tokens, emblems, planes, memorabilia, …) and other
//! languages are hidden unless the query asks for them ([`sql::visibility`]).

pub mod ast;
pub mod filters;
pub mod functions;
mod lexer;
mod parser;
pub mod regex;
mod sql;
pub mod tags;

#[cfg(test)]
mod parse_tests;
#[cfg(test)]
mod tests;

pub(crate) use parser::language;
pub(crate) use sql::commander_sql;

use rusqlite::Connection;

pub use ast::Expr;
pub use parser::{ParseError, parse};

use crate::cards::{SUMMARY_COLUMNS, summary_row};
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
    /// `true`: every matching printing, as if the query said
    /// `unique:prints` (a `unique:` keyword in the query still wins).
    pub all_prints: bool,
    /// Only printings in the user's collection (`collection_cards`). Needs a
    /// user connection ([`crate::db::open_user`]).
    pub owned_only: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            limit: 100,
            all_prints: false,
            owned_only: false,
        }
    }
}

/// One page of search results.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchResults {
    /// At most [`SearchOptions::limit`] cards.
    pub cards: Vec<CardSummary>,
    /// More cards matched than `limit`.
    pub has_more: bool,
    /// The query's `display:` keyword, if any (a hint for the UI).
    pub display: Option<ast::DisplayMode>,
}

/// Run `query` against the local catalog. A blank query returns no results.
pub fn search(
    conn: &Connection,
    query: &str,
    opts: &SearchOptions,
) -> Result<SearchResults, Error> {
    if query.trim().is_empty() || opts.limit == 0 {
        return Ok(SearchResults::default());
    }
    run(conn, &parse(query)?, opts)
}

/// Like [`search`], with each illustration once (as for `unique:art`, which
/// wins over the query's own `unique:`).
pub(crate) fn search_art(
    conn: &Connection,
    query: &str,
    limit: usize,
) -> Result<Vec<CardSummary>, Error> {
    let by_art = ast::QueryOption::Unique(ast::Unique::Art);
    let expr = Expr::And(vec![
        parse(query)?,
        Expr::Filter(ast::Filter::Option(by_art)),
    ]);
    let opts = SearchOptions {
        limit,
        ..Default::default()
    };
    Ok(run(conn, &expr, &opts)?.cards)
}

fn run(conn: &Connection, expr: &Expr, opts: &SearchOptions) -> Result<SearchResults, Error> {
    let built = build_query(expr, opts);
    let mut stmt = conn.prepare(&built.sql)?;
    let mut cards = stmt
        .query_map(rusqlite::params_from_iter(built.params), summary_row)?
        .collect::<Result<Vec<_>, _>>()?;
    let has_more = cards.len() > opts.limit;
    cards.truncate(opts.limit);
    Ok(SearchResults {
        cards,
        has_more,
        display: built.display,
    })
}

/// The printing to use for an Oracle card when a deck list or collection
/// names none: Scryfall's default preference (what `unique:cards` shows)
/// among the default-language printings, except that printings you can't
/// play in a sanctioned event (memorabilia such as 30th Anniversary or
/// gold-bordered cards, box sets like Secret Lair, Un-sets) only win when
/// there's nothing else. Falls back to any printing. `None` if the catalog
/// has no printing of `oracle_id` (`coalesce(oracle_id, id)`).
pub fn default_printing(conn: &Connection, oracle_id: &str) -> rusqlite::Result<Option<String>> {
    use rusqlite::OptionalExtension as _;
    let pref = sql::preference(&sql::Settings::default());
    conn.prepare_cached(&format!(
        "SELECT cards.id FROM cards
         WHERE cards.oracle_id = ?1 OR (cards.oracle_id IS NULL AND cards.id = ?1)
         ORDER BY cards.is_default DESC,
                  cards.set_type NOT IN ('memorabilia', 'box', 'funny') DESC,
                  {pref} DESC, cards.id LIMIT 1"
    ))?
    .query_row([oracle_id], |r| r.get(0))
    .optional()
}

/// `query`'s conditions as an SQL boolean over one row of a table named
/// `cards`, with its bound parameters (numbered `?1`, `?2`, …), for
/// filtering other tables by a search (e.g. the collection:
/// `card_id IN (SELECT cards.id FROM cards WHERE <filter>)`).
///
/// Search's default visibility rules ([`sql::visibility`]) are included, so
/// a filter hides what a search would (other-language printings without a
/// `lang:` term, tokens without `t:token`, …). Display keywords (`unique:`,
/// `order:`, `prefer:`, `cheapest:`, `display:`) are ignored. A blank
/// query is a parse error; callers decide what blank means.
pub(crate) fn card_filter(query: &str) -> Result<(String, Vec<rusqlite::types::Value>), Error> {
    let compiled = sql::compile(&parse(query)?);
    let conds: Vec<String> = compiled
        .sql
        .into_iter()
        .chain(sql::visibility(&compiled.settings))
        .map(|c| format!("({c})"))
        .collect();
    let sql = if conds.is_empty() {
        "1".to_string()
    } else {
        conds.join(" AND ")
    };
    Ok((sql, compiled.params))
}

struct Built {
    sql: String,
    params: Vec<rusqlite::types::Value>,
    display: Option<ast::DisplayMode>,
}

/// Full SQL statement and its parameters for `expr`. Selects up to
/// `opts.limit + 1` rows: the extra one tells whether there are more.
///
/// - `unique:cards` (default): one row per Oracle card, the matching
///   printing ranked highest by [`sql::preference`] (`prefer:`, or
///   Scryfall's default preference; `cheapest:` ranks by price and drops
///   printings without one). `unique:art`: the same per illustration.
///   `unique:prints`: every matching printing.
/// - Sorted by the `order:` key (name by default) in its default direction
///   or `direction:`, then by name, then by preference (so `unique:prints`
///   lists a card's printings like Scryfall: regular, newest first).
fn build_query(expr: &Expr, opts: &SearchOptions) -> Built {
    use ast::Unique;
    let compiled = sql::compile(expr);
    let settings = &compiled.settings;

    // The query's own conditions first: they're usually the most selective,
    // and SQLite evaluates AND left to right.
    let mut conds: Vec<String> = compiled.sql.into_iter().collect();
    conds.extend(sql::visibility(settings));
    if opts.owned_only {
        conds.push(
            "cards.id IN (SELECT card_id FROM collection_cards WHERE deleted_at IS NULL)".into(),
        );
    }
    if let Some(c) = settings.cheapest {
        conds.push(format!(
            "{} IS NOT NULL",
            match c {
                ast::Currency::Usd => "cards.usd",
                ast::Currency::Eur => "cards.eur",
                ast::Currency::Tix => "cards.tix",
            }
        ));
    }
    let where_clause = if conds.is_empty() {
        "1".to_string()
    } else {
        conds.join(" AND ")
    };

    let mut params = compiled.params;
    let limit = opts.limit.saturating_add(1);
    params.push(i64::try_from(limit).unwrap_or(i64::MAX).into());
    let limit = format!("?{}", params.len());

    let unique = if settings.cheapest.is_some() {
        Unique::Cards
    } else {
        settings.unique.unwrap_or(if opts.all_prints {
            Unique::Prints
        } else {
            Unique::Cards
        })
    };
    let pref = sql::preference(settings);
    let keys = sql::order_keys(settings);

    // Sort keys are selected as columns (k0, k1, …) so that in the grouped
    // shapes they are evaluated on the chosen printing.
    let mut select = vec![
        "cards.id AS pick".to_string(),
        "cards.name_folded AS sort_name".to_string(),
    ];
    // (column, descending?), applied inside the page query and again outside.
    let mut cols = Vec::new();
    for (i, (k, desc)) in keys.iter().enumerate() {
        select.push(format!("{k} AS k{i}"));
        // Missing values sort last in either direction.
        cols.push((format!("(k{i} IS NULL)"), false));
        cols.push((format!("k{i}"), *desc));
    }
    cols.push(("sort_name".into(), false));
    cols.push(("pref".into(), true));
    cols.push(("pick".into(), false));
    let order_by = |prefix: &str| -> String {
        cols.iter()
            .map(|(c, desc)| {
                let c = match c.strip_prefix('(') {
                    Some(inner) => format!("({prefix}{inner}"),
                    None => format!("{prefix}{c}"),
                };
                if *desc { format!("{c} DESC") } else { c }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let order = order_by("");

    // Pick the page of ids from narrow rows first, then join back to
    // `cards` (and `card_images`, which may have no row) for the wide
    // columns of just those rows.
    // Sort keys that are the same on every printing of a card.
    let card_level_order = matches!(
        settings.order.unwrap_or(ast::OrderKey::Name),
        ast::OrderKey::Name | ast::OrderKey::Cmc | ast::OrderKey::Edhrec | ast::OrderKey::Penny
    );
    let page = match unique {
        Unique::Prints => format!(
            "SELECT {}, {pref} AS pref FROM cards WHERE {where_clause} ORDER BY {order} LIMIT {limit}",
            select.join(", ")
        ),
        // One row per card, sorted by a card-level key: find the page of
        // cards first, then rank printings only for those cards. Ranking
        // every matching printing is most of the cost of broad queries
        // (`t:creature`: 90 → 50 ms).
        Unique::Cards if card_level_order => {
            const GROUP: &str = "coalesce(cards.oracle_id, cards.id)";
            let ks: String = keys
                .iter()
                .enumerate()
                .map(|(i, (k, _))| format!(", min({k}) AS k{i}"))
                .collect();
            let k_cols: String = (0..keys.len()).map(|i| format!(", g.k{i}")).collect();
            format!(
                "SELECT (SELECT cards.id FROM cards \
                         WHERE (cards.oracle_id = g.pick OR (cards.oracle_id IS NULL AND cards.id = g.pick)) \
                         AND {where_clause} ORDER BY {pref} DESC, cards.id LIMIT 1) AS pick, \
                        g.sort_name AS sort_name{k_cols}, 0 AS pref \
                 FROM (SELECT {GROUP} AS pick, min(cards.name_folded) AS sort_name{ks} \
                       FROM cards WHERE {where_clause} GROUP BY {GROUP} \
                       ORDER BY {} LIMIT {limit}) AS g",
                order.replace(", pref DESC", "")
            )
        }
        Unique::Cards | Unique::Art => {
            let group = if unique == Unique::Cards {
                "coalesce(cards.oracle_id, cards.id)"
            } else {
                "coalesce(cards.illustration_id, cards.id)"
            };
            // SQLite's documented bare-column rule: with a single max()
            // aggregate, the other columns come from the max row. Measured
            // ~2x faster than row_number() OVER (PARTITION BY …).
            format!(
                "SELECT {}, max({pref}) AS pref FROM cards WHERE {where_clause} \
                 GROUP BY {group} ORDER BY {order} LIMIT {limit}",
                select.join(", ")
            )
        }
    };
    let sql = format!(
        "SELECT {SUMMARY_COLUMNS} FROM ({page}) AS page JOIN cards c ON c.id = page.pick \
         LEFT JOIN card_images i ON i.card_id = page.pick \
         ORDER BY {}",
        order_by("page.")
    );

    Built {
        sql,
        params,
        display: settings.display,
    }
}

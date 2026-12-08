//! Data derived from the whole catalog after the cards are loaded: which
//! printings are in the default search universe (`is_default`), the `new_*`
//! "first printing with …" flags, and `oracle_stats`.
//!
//! All of it is set-based SQL (window functions and aggregates over one scan
//! each), run inside the import transaction.

use rusqlite::Transaction;

/// Printing order within an Oracle card: release date, then set code, then
/// collector number (numerically by its leading digits, so "9" < "10", then
/// as text, so "10" < "10a"), then id so ties are deterministic.
const PRINT_ORDER: &str =
    "released_at, set_code, CAST(collector_number AS INTEGER), collector_number, id";

pub(super) fn run(tx: &Transaction) -> rusqlite::Result<()> {
    is_default(tx)?;
    new_flags(tx)?;
    oracle_stats(tx)?;
    Ok(())
}

/// `is_default`: English printings, plus non-English printings with no
/// English printing at the same set code and collector number (cards never
/// printed in English, e.g. Japanese-only promos). That is what Scryfall's
/// `default_cards` holds, so a `default_cards` import gets 1 everywhere; an
/// `all_cards` import gets 0 on the translations.
///
/// Rows are inserted with the column's default of 1, so only non-English
/// rows need checking.
fn is_default(tx: &Transaction) -> rusqlite::Result<()> {
    tx.execute_batch(
        "UPDATE cards SET is_default = 0
         WHERE lang <> 'en'
           AND EXISTS (SELECT 1 FROM cards AS en
                       WHERE en.set_code = cards.set_code
                         AND en.collector_number = cards.collector_number
                         AND en.lang = 'en');",
    )
}

/// The `new_*` flags: 1 on the first printing (in [`PRINT_ORDER`]) of an
/// Oracle card with a given value.
///
/// - `new_rarity`, `new_art`, `new_artist`, `new_flavor`, `new_frame` rank
///   default printings only (`is_default = 1`), so translations never
///   compete with the printing they translate.
/// - A missing value is never "new": a printing with no `illustration_id`,
///   no artist, no (or empty) flavor text or no frame gets 0 for that flag.
///   So a card's first printing without flavor text doesn't make `new:flavor`
///   match, and the first printing that has some does.
/// - Non-default printings (translations, only in an `all_cards` import)
///   copy the flags of the default printing with the same set code and
///   collector number: a Japanese copy of the first printing with an art
///   is itself a printing with new art.
/// - `new_language` ranks all printings, partitioned by language: 1 on the
///   first printing of the Oracle card in each language.
/// - Cards with no `oracle_id` get 0 everywhere.
///
/// Every row was just inserted with all flags at 0, so only 1s are written.
fn new_flags(tx: &Transaction) -> rusqlite::Result<()> {
    // Number every printing once in print order (`ord`, unique, the temp
    // table's rowid), so each flag is a cheap `min(ord)` per (Oracle card,
    // value) group rather than a window sort over the wide sort key. Flags
    // are collected in the narrow temp table, then written to `cards` in one
    // pass (rewriting wide `cards` rows once per flag was the slow part).
    const FLAGS: [(&str, &str, bool); 6] = [
        // (flag column, value column, default printings only)
        ("new_rarity", "rarity", true),
        ("new_art", "illustration_id", true),
        ("new_artist", "artist", true),
        ("new_flavor", "flavor_text", true),
        ("new_frame", "frame", true),
        ("new_language", "lang", false),
    ];
    let flag_cols: String = FLAGS
        .iter()
        .map(|(flag, ..)| format!(", {flag} INTEGER NOT NULL DEFAULT 0"))
        .collect();
    let mut sql = format!(
        "DROP TABLE IF EXISTS temp.derive_prints;
         CREATE TEMP TABLE derive_prints (
             ord INTEGER PRIMARY KEY, rid INTEGER NOT NULL, is_default INTEGER NOT NULL,
             oracle_id TEXT NOT NULL, lang TEXT, rarity TEXT, illustration_id TEXT,
             artist TEXT, flavor_text TEXT, frame TEXT {flag_cols}
         );
         INSERT INTO derive_prints
             (ord, rid, is_default, oracle_id, lang, rarity, illustration_id,
              artist, flavor_text, frame)
         SELECT row_number() OVER (ORDER BY {PRINT_ORDER}), rowid, is_default,
                oracle_id, lang, rarity, illustration_id,
                nullif(artist, ''), nullif(flavor_text, ''), nullif(frame, '')
         FROM cards
         WHERE oracle_id IS NOT NULL;
"
    );
    for (flag, value, default_only) in FLAGS {
        let only_default = if default_only {
            "AND is_default = 1"
        } else {
            ""
        };
        sql.push_str(&format!(
            "UPDATE derive_prints SET {flag} = 1 WHERE ord IN (
                 SELECT min(ord) FROM derive_prints
                 WHERE {value} IS NOT NULL {only_default}
                 GROUP BY oracle_id, {value});
"
        ));
    }
    let set: Vec<String> = FLAGS
        .iter()
        .map(|(flag, ..)| format!("{flag} = p.{flag}"))
        .collect();
    let any: Vec<String> = FLAGS.iter().map(|(flag, ..)| format!("p.{flag}")).collect();
    sql.push_str(&format!(
        "UPDATE cards SET {set}
         FROM derive_prints AS p
         WHERE cards.rowid = p.rid AND ({any});
         DROP TABLE temp.derive_prints;

         UPDATE cards
         SET new_rarity = d.new_rarity, new_art = d.new_art, new_artist = d.new_artist,
             new_flavor = d.new_flavor, new_frame = d.new_frame
         FROM cards AS d
         WHERE cards.is_default = 0
           AND d.is_default = 1
           AND d.set_code = cards.set_code
           AND d.collector_number = cards.collector_number
           AND d.oracle_id IS cards.oracle_id
           AND (d.new_rarity OR d.new_art OR d.new_artist OR d.new_flavor OR d.new_frame);",
        set = set.join(", "),
        any = any.join(" OR "),
    ));
    tx.execute_batch(&sql)
}

/// `oracle_stats`, one row per Oracle card, over default printings:
/// printings, printings available in paper (`games` has `"paper"`), distinct
/// sets, distinct sets with a paper printing, distinct illustrations.
fn oracle_stats(tx: &Transaction) -> rusqlite::Result<()> {
    tx.execute_batch(
        "DELETE FROM oracle_stats;
         INSERT INTO oracle_stats (oracle_id, prints, paper_prints, sets, paper_sets, illustrations)
         SELECT oracle_id,
                count(*),
                sum(paper),
                count(DISTINCT set_code),
                count(DISTINCT CASE WHEN paper THEN set_code END),
                count(DISTINCT illustration_id)
         FROM (SELECT oracle_id, set_code, illustration_id,
                      instr(games, '\"paper\"') > 0 AS paper
               FROM cards
               WHERE is_default = 1 AND oracle_id IS NOT NULL)
         GROUP BY oracle_id;",
    )
}

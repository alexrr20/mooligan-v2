//! Streaming import of a Scryfall bulk JSON file into SQLite.
//!
//! Two bulk formats are supported, plain or gzipped (detected by content):
//!
//! - JSON Lines (what Scryfall serves today): read one line at a time.
//! - A single JSON array (Scryfall's legacy `.json` bulk files). Instead of
//!   parsing it into memory we drive serde_json with a [`Visitor`] whose
//!   `visit_seq` deserializes one [`Card`] at a time.
//!
//! Either way each card is inserted as soon as it is parsed, so memory use
//! stays flat no matter how large the file is.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use flate2::bufread::MultiGzDecoder;
use rusqlite::{CachedStatement, Connection, Transaction, params};
use serde::de::{self, Deserializer, SeqAccess, Visitor};

use super::scryfall::{Card, Face, ImageUris, JsonArray, MeldRole, is_extra};
use super::{Error, ImportStats};
use super::{derive, reminder};
use crate::model::{color, text};

const BUF_SIZE: usize = 1 << 20;

const INSERT_CARD: &str = "
INSERT INTO cards (
    id, oracle_id, name, name_folded, lang, layout,
    mana_cost, cmc, type_line, oracle_text, power, toughness,
    loyalty, defense, colors, color_identity, keywords, legal_formats,
    banned_formats, restricted_formats, set_code, set_name, collector_number, rarity,
    released_at, artist, digital, usd, usd_foil, eur,
    tix, edhrec_rank, oracle_text_plain, flavor_text, watermark, frame,
    frame_effects, border_color, security_stamp, finishes, games, promo_types,
    produced_mana, color_indicator, set_type, full_art, textless, oversized,
    highres_image, promo, reprint, reserved, game_changer, booster,
    story_spotlight, variation, content_warning, illustration_id, artist_count, penny_rank,
    preview_source, previewed_at, image_updated_at, meld_role, eur_foil
) VALUES (
    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
    ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24,
    ?25, ?26, ?27, ?28, ?29, ?30, ?31, ?32, ?33, ?34, ?35, ?36,
    ?37, ?38, ?39, ?40, ?41, ?42, ?43, ?44, ?45, ?46, ?47, ?48,
    ?49, ?50, ?51, ?52, ?53, ?54, ?55, ?56, ?57, ?58, ?59, ?60,
    ?61, ?62, ?63, ?64, ?65
)";

const INSERT_IMAGES: &str = "
INSERT INTO card_images (card_id, small, normal, large, art_crop)
VALUES (?1, ?2, ?3, ?4, ?5)";

const INSERT_FACE: &str = "
INSERT INTO card_faces (
    card_id, face_index, name, name_folded, mana_cost, type_line, oracle_text,
    power, toughness, loyalty, defense, colors,
    image_normal, image_large, image_art_crop,
    oracle_text_plain, flavor_text, artist, watermark, color_indicator
) VALUES (
    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
    ?16, ?17, ?18, ?19, ?20
)";

const INSERT_TOKEN: &str = "
INSERT OR IGNORE INTO card_tokens (card_id, token_id) VALUES (?1, ?2)";

pub(super) fn import_file(conn: &mut Connection, path: &Path) -> Result<ImportStats, Error> {
    let mut file = BufReader::with_capacity(BUF_SIZE, File::open(path)?);
    let gzipped = file.fill_buf()?.starts_with(&[0x1f, 0x8b]);

    let tx = conn.transaction()?;
    tx.execute_batch(
        "DELETE FROM card_tokens; DELETE FROM card_images; DELETE FROM card_faces;
         DELETE FROM cards;",
    )?;

    let (stats, unknown_formats) = {
        let mut sink = Sink::new(&tx)?;
        if gzipped {
            let gz = MultiGzDecoder::new(file);
            import_reader(BufReader::with_capacity(BUF_SIZE, gz), &mut sink)?;
        } else {
            import_reader(file, &mut sink)?;
        }
        (sink.stats, sink.unknown_formats)
    };
    derive::run(&tx)?;

    let source = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    {
        let mut meta =
            tx.prepare_cached("INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)")?;
        meta.execute(params!["catalog.source_file", source])?;
        meta.execute(params!["catalog.imported_at", now.to_string()])?;
        let unknown = unknown_formats.into_iter().collect::<Vec<_>>().join(",");
        meta.execute(params!["catalog.unknown_formats", unknown])?;
    }
    tx.commit()?;
    // An import rewrites the whole catalog through the WAL; fold it back
    // into the database file now instead of leaving a WAL as large as the
    // catalog until some later checkpoint. Best effort: a reader holding
    // the WAL open just makes this a partial checkpoint.
    let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    Ok(stats)
}

/// Dispatch on the first non-whitespace byte: `[` is a JSON array of cards,
/// `{` is JSON Lines.
fn import_reader<R: BufRead>(mut r: R, sink: &mut Sink) -> Result<(), Error> {
    match skip_whitespace(&mut r)? {
        Some(b'[') => import_array(r, sink),
        Some(b'{') => import_lines(r, sink),
        Some(b) => Err(Error::Format(format!(
            "unexpected first byte {:?}",
            b as char
        ))),
        None => Err(Error::Format("file is empty".into())),
    }
}

/// Consume leading whitespace and return the next byte without consuming it.
fn skip_whitespace(r: &mut impl BufRead) -> std::io::Result<Option<u8>> {
    loop {
        let buf = r.fill_buf()?;
        if buf.is_empty() {
            return Ok(None);
        }
        match buf.iter().position(|b| !b.is_ascii_whitespace()) {
            Some(i) => {
                let b = buf[i];
                r.consume(i);
                return Ok(Some(b));
            }
            None => {
                let n = buf.len();
                r.consume(n);
            }
        }
    }
}

/// Legacy format: one JSON array. Parsed incrementally by [`CardsVisitor`].
fn import_array(r: impl BufRead, sink: &mut Sink) -> Result<(), Error> {
    let mut de = serde_json::Deserializer::from_reader(r);
    let parsed = de.deserialize_seq(CardsVisitor { sink: &mut *sink });
    // A database error aborts parsing via a placeholder serde error;
    // report the real one.
    if let Some(e) = sink.db_error.take() {
        return Err(e.into());
    }
    parsed?;
    de.end()?;
    Ok(())
}

/// Current format: one card object per line. Each line is read into a reused
/// buffer and parsed from the slice, which is much faster than serde_json's
/// byte-at-a-time reader.
fn import_lines(mut r: impl BufRead, sink: &mut Sink) -> Result<(), Error> {
    let mut line = String::with_capacity(16 * 1024);
    let mut n = 0;
    loop {
        line.clear();
        if r.read_line(&mut line)? == 0 {
            return Ok(());
        }
        n += 1;
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        let card: Card =
            serde_json::from_str(text).map_err(|source| Error::JsonLine { line: n, source })?;
        sink.insert(&card)?;
    }
}

/// Visits the top-level array, inserting each card as it is parsed.
struct CardsVisitor<'a, 'conn> {
    sink: &'a mut Sink<'conn>,
}

impl<'de> Visitor<'de> for CardsVisitor<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON array of Scryfall card objects")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while let Some(card) = seq.next_element::<Card>()? {
            if let Err(e) = self.sink.insert(&card) {
                let msg = format!("failed to insert card {} ({})", card.id, card.name);
                self.sink.db_error = Some(e);
                return Err(de::Error::custom(msg));
            }
        }
        Ok(())
    }
}

struct Sink<'conn> {
    card: CachedStatement<'conn>,
    images: CachedStatement<'conn>,
    face: CachedStatement<'conn>,
    token: CachedStatement<'conn>,
    stats: ImportStats,
    /// Distinct legality keys not in [`crate::model::format::ALL`], sorted.
    unknown_formats: BTreeSet<String>,
    db_error: Option<rusqlite::Error>,
}

impl<'conn> Sink<'conn> {
    fn new(tx: &'conn Transaction<'_>) -> rusqlite::Result<Self> {
        Ok(Sink {
            card: tx.prepare_cached(INSERT_CARD)?,
            images: tx.prepare_cached(INSERT_IMAGES)?,
            face: tx.prepare_cached(INSERT_FACE)?,
            token: tx.prepare_cached(INSERT_TOKEN)?,
            stats: ImportStats::default(),
            unknown_formats: BTreeSet::new(),
            db_error: None,
        })
    }

    fn insert(&mut self, c: &Card) -> rusqlite::Result<()> {
        let faces = c.card_faces.as_deref().unwrap_or(&[]);
        let front = faces.first();

        let oracle_id = c
            .oracle_id
            .as_deref()
            .or_else(|| front.and_then(|f| f.oracle_id.as_deref()));
        let cmc = c.cmc.or_else(|| front.and_then(|f| f.cmc)).unwrap_or(0.0);
        let colors = match c.colors {
            Some(m) => m.0,
            None => faces.iter().fold(0, |acc, f| acc | face_colors(f, 0)),
        };
        let mana_cost = or_join(
            &c.mana_cost,
            faces.iter().map(|f| f.mana_cost.as_deref()),
            " // ",
        );
        let type_line = or_join(
            &c.type_line,
            faces.iter().map(|f| f.type_line.as_deref()),
            " // ",
        );
        let oracle_text = or_join(
            &c.oracle_text,
            faces.iter().map(|f| f.oracle_text.as_deref()),
            "\n//\n",
        );
        let power = c
            .power
            .as_deref()
            .or_else(|| front.and_then(|f| f.power.as_deref()));
        let toughness = c
            .toughness
            .as_deref()
            .or_else(|| front.and_then(|f| f.toughness.as_deref()));
        let loyalty = c
            .loyalty
            .as_deref()
            .or_else(|| front.and_then(|f| f.loyalty.as_deref()));
        let defense = c
            .defense
            .as_deref()
            .or_else(|| front.and_then(|f| f.defense.as_deref()));
        let (legal, banned, restricted) = c
            .legalities
            .as_ref()
            .map_or((0, 0, 0), |l| (l.legal, l.banned, l.restricted));
        let images = c
            .image_uris
            .as_ref()
            .or_else(|| front.and_then(|f| f.image_uris.as_ref()));
        let prices = c.prices.as_ref();
        let price = |p: Option<&String>| p.and_then(|s| s.parse::<f64>().ok());

        // Same shape as `oracle_text`: the top-level text if Scryfall gave
        // one, else the faces' texts joined.
        let oracle_text_plain = match &c.oracle_text {
            Some(t) => Some(reminder::strip(t)),
            None => join_faces(
                faces
                    .iter()
                    .map(|f| f.oracle_text.as_deref().map(reminder::strip)),
                "\n//\n",
            ),
        };
        let flavor_text = or_join(
            &c.flavor_text,
            faces.iter().map(|f| f.flavor_text.as_deref()),
            "\n//\n",
        );
        // Scryfall puts watermarks on the faces of multi-faced cards only;
        // the card gets the first face's so `wm:` finds the card.
        let watermark = c
            .watermark
            .as_deref()
            .or_else(|| faces.iter().find_map(|f| f.watermark.as_deref()));
        let color_indicator = faces
            .iter()
            .filter_map(|f| f.color_indicator)
            .chain(c.color_indicator)
            .map(|m| m.0)
            .reduce(|a, b| a | b);
        let illustration_id = c
            .illustration_id
            .as_deref()
            .or_else(|| front.and_then(|f| f.illustration_id.as_deref()));
        let artist_count = match &c.artist_ids {
            Some(ids) if !ids.is_empty() => {
                let mut seen: Vec<&str> = Vec::with_capacity(ids.len());
                for id in ids {
                    if !seen.contains(&id.as_str()) {
                        seen.push(id);
                    }
                }
                seen.len()
            }
            _ => usize::from(c.artist.as_deref().is_some_and(|a| !a.is_empty())),
        };
        let preview = c.preview.as_ref();

        self.card.execute(params![
            c.id,
            oracle_id,
            c.name,
            text::fold(&c.name),
            c.lang,
            c.layout,
            mana_cost,
            cmc,
            type_line,
            oracle_text,
            power,
            toughness,
            loyalty,
            defense,
            colors,
            c.color_identity.map_or(0, |m| m.0),
            c.keywords.as_ref().map_or("[]", |k| k.0.as_str()),
            legal,
            banned,
            restricted,
            c.set_code,
            c.set_name,
            c.collector_number,
            c.rarity,
            c.released_at,
            c.artist,
            c.digital,
            price(prices.and_then(|p| p.usd.as_ref())),
            price(prices.and_then(|p| p.usd_foil.as_ref())),
            price(prices.and_then(|p| p.eur.as_ref())),
            price(prices.and_then(|p| p.tix.as_ref())),
            c.edhrec_rank,
            oracle_text_plain,
            flavor_text,
            watermark,
            c.frame,
            json_text(&c.frame_effects),
            c.border_color,
            c.security_stamp,
            json_text(&c.finishes),
            json_text(&c.games),
            json_text(&c.promo_types),
            c.produced_mana.map_or(0, |m| m.0),
            color_indicator,
            c.set_type,
            c.full_art,
            c.textless,
            c.oversized,
            c.highres_image,
            c.promo,
            c.reprint,
            c.reserved,
            c.game_changer,
            c.booster,
            c.story_spotlight,
            c.variation,
            c.content_warning,
            illustration_id,
            artist_count,
            c.penny_rank,
            preview.and_then(|p| p.source.as_deref()),
            preview.and_then(|p| p.previewed_at.as_deref()),
            c.image_updated_at,
            c.all_parts.role_of(&c.id).map(MeldRole::as_str),
            price(prices.and_then(|p| p.eur_foil.as_ref())),
        ])?;
        self.stats.cards += 1;

        if let Some(i) = images.filter(|i| {
            i.small.is_some() || i.normal.is_some() || i.large.is_some() || i.art_crop.is_some()
        }) {
            self.images
                .execute(params![c.id, i.small, i.normal, i.large, i.art_crop])?;
            self.stats.images += 1;
        }

        // A token lists what makes it, and itself.
        if !type_line.as_deref().is_some_and(is_extra) {
            for token in &c.all_parts.tokens {
                self.token.execute([&c.id, token])?;
            }
        }

        if let Some(l) = &c.legalities {
            self.stats.unknown_formats += l.unknown.len();
            for key in &l.unknown {
                if !self.unknown_formats.contains(key) {
                    self.unknown_formats.insert(key.clone());
                }
            }
        }

        for (i, f) in faces.iter().enumerate() {
            let images = f.image_uris.as_ref();
            self.face.execute(params![
                c.id,
                i,
                f.name,
                text::fold(&f.name),
                f.mana_cost,
                f.type_line,
                f.oracle_text,
                f.power,
                f.toughness,
                f.loyalty,
                f.defense,
                face_colors(f, colors),
                image(images, |i| &i.normal),
                image(images, |i| &i.large),
                image(images, |i| &i.art_crop),
                f.oracle_text.as_deref().map(reminder::strip),
                f.flavor_text,
                f.artist,
                f.watermark,
                f.color_indicator.map(|m| m.0),
            ])?;
            self.stats.faces += 1;
        }
        Ok(())
    }
}

/// A face's colors. Scryfall omits per-face `colors` for layouts printed on a
/// single card image (split, adventure, flip, prepare), so derive them from
/// the face's mana cost; a face with no mana cost (the bottom half of a flip
/// card) has the card's colors.
fn face_colors(f: &Face, card_colors: u8) -> u8 {
    if let Some(m) = f.colors {
        return m.0;
    }
    match f.mana_cost.as_deref() {
        Some(cost) if !cost.is_empty() => colors_from_mana_cost(cost),
        _ => card_colors,
    }
}

/// Colors of the symbols in a mana cost: `{2}{W/U}{G/P}` → W|U|G.
pub(super) fn colors_from_mana_cost(cost: &str) -> u8 {
    cost.split(['{', '}', '/'])
        .fold(0, |acc, part| acc | color::from_letters([part]))
}

/// A JSON array column's text, `[]` when Scryfall omitted the field.
fn json_text(a: &Option<JsonArray>) -> &str {
    a.as_ref().map_or("[]", |a| a.0.as_str())
}

fn image(uris: Option<&ImageUris>, pick: impl Fn(&ImageUris) -> &Option<String>) -> Option<&str> {
    uris.and_then(|u| pick(u).as_deref())
}

/// `top` if Scryfall gave it, else the non-empty face values joined with
/// `sep`. `None` if neither the card nor any face has the field; `Some("")` if
/// faces have it but all are empty (e.g. a land's mana cost).
fn or_join<'a>(
    top: &'a Option<String>,
    faces: impl Iterator<Item = Option<&'a str>>,
    sep: &str,
) -> Option<Cow<'a, str>> {
    if let Some(t) = top {
        return Some(t.as_str().into());
    }
    join_faces(faces.map(|f| f.map(Cow::Borrowed)), sep)
}

/// The non-empty face values joined with `sep`; `None` if no face has the
/// field, `Some("")` if all that have it are empty.
fn join_faces<'a>(
    faces: impl Iterator<Item = Option<Cow<'a, str>>>,
    sep: &str,
) -> Option<Cow<'a, str>> {
    let mut any = false;
    let mut out = String::new();
    for v in faces.flatten() {
        any = true;
        if v.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str(sep);
        }
        out.push_str(&v);
    }
    any.then(|| out.into())
}

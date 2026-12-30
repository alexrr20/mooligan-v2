//! Helpers shared by the deck and collection commands.

use std::io::{Read as _, Write as _};
use std::path::Path;

use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use scrollrack_core::cards;
use scrollrack_core::deck_sites::{self, SiteDeck};
use scrollrack_core::decklist::{self, ImportReport};
use scrollrack_core::model::{Finish, color};

/// A card named on the command line, resolved to a catalog printing.
pub struct CardRef {
    pub card_id: String,
    pub oracle_id: String,
    pub name: String,
    pub set_code: String,
    pub collector_number: String,
    /// The user picked this printing (a Scryfall id or `(SET)`), rather
    /// than getting the card's default printing.
    pub exact_printing: bool,
    /// From a `*F*` / `*E*` marker in the input.
    pub finish: Option<Finish>,
}

impl CardRef {
    /// "Lightning Bolt (M10 146)".
    pub fn label(&self) -> String {
        format!(
            "{} ({} {})",
            self.name,
            self.set_code.to_uppercase(),
            self.collector_number
        )
    }
}

/// Whether `s` looks like a Scryfall id (a UUID).
pub fn is_scryfall_id(s: &str) -> bool {
    let s = s.trim();
    s.len() == 36
        && s.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// Resolve a Scryfall printing id, or a card name as a deck list line
/// names it (`Lightning Bolt`, `Lightning Bolt (M10) 146`, `Fire // Ice`).
pub fn resolve_card(conn: &Connection, input: &str) -> Result<CardRef> {
    let input = input.trim();
    if is_scryfall_id(input) {
        let id = input.to_ascii_lowercase();
        let Some(card) = cards::card(conn, &id)? else {
            bail!("no printing with id {id} in the catalog");
        };
        return Ok(CardRef {
            oracle_id: card.oracle_id.clone().unwrap_or_else(|| card.id.clone()),
            card_id: card.id,
            name: card.name,
            set_code: card.set_code,
            collector_number: card.collector_number,
            exact_printing: true,
            finish: None,
        });
    }
    if input.is_empty() {
        bail!("no card given");
    }
    // A leading quantity, so names starting with a number stay names.
    let list = decklist::parse(&format!("1 {input}"));
    if let Some(e) = list.errors.first() {
        bail!("can't read card `{input}`: {}", e.message);
    }
    let [entry] = list.entries.as_slice() else {
        bail!("can't read card `{input}`");
    };
    let resolved = decklist::resolve(conn, &list)?;
    let Some(r) = resolved.entries.into_iter().next() else {
        bail!("no card named `{}` in the catalog", entry.name);
    };
    if !r.printing_matched {
        eprintln!(
            "warning: printing {} {} of {} not found; using the default printing",
            entry.set_code.as_deref().unwrap_or("").to_uppercase(),
            entry.collector_number.as_deref().unwrap_or(""),
            r.name
        );
    }
    let card = cards::card(conn, &r.card_id)?
        .with_context(|| format!("resolved printing {} is missing", r.card_id))?;
    Ok(CardRef {
        exact_printing: r.printing_matched && entry.set_code.is_some(),
        finish: entry.finish,
        card_id: r.card_id,
        oracle_id: r.oracle_id,
        name: r.name,
        set_code: card.set_code,
        collector_number: card.collector_number,
    })
}

/// The card list in a file, on stdin for `-`, or of the deck a link is to.
pub fn read_list(from: &str) -> Result<SiteDeck> {
    let text = if from == "-" {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .context("reading stdin")?;
        text
    } else if let Some(link) = deck_sites::find(from).filter(|_| !Path::new(from).exists()) {
        return Ok(deck_sites::fetch(&link?)?);
    } else {
        decklist::read_file(Path::new(from)).with_context(|| format!("reading {from}"))?
    };
    Ok(SiteDeck {
        name: None,
        format: None,
        text,
        likes: 0,
    })
}

/// Write `text` to a file, or stdout when `path` is `None`.
pub fn write_output(path: Option<&Path>, text: &str) -> Result<()> {
    match path {
        Some(p) => {
            std::fs::write(p, text).with_context(|| format!("writing {}", p.display()))?;
            eprintln!("wrote {}", p.display());
        }
        None => {
            let mut out = std::io::stdout().lock();
            out.write_all(text.as_bytes())?;
            if !text.is_empty() && !text.ends_with('\n') {
                out.write_all(b"\n")?;
            }
        }
    }
    Ok(())
}

/// An import's problems, on stderr.
pub fn print_report(report: &ImportReport) {
    for e in &report.errors {
        eprintln!("line {}: can't read `{}`: {}", e.line, e.text, e.message);
    }
    for u in &report.unresolved {
        eprintln!("line {}: no card named `{}`", u.line, u.name);
    }
    for r in &report.inexact {
        eprintln!(
            "line {}: printing {} {} of {} not found; imported another",
            r.entry.line,
            r.entry.set_code.as_deref().unwrap_or("").to_uppercase(),
            r.entry.collector_number.as_deref().unwrap_or(""),
            r.name
        );
    }
    for s in &report.short {
        let e = &s.line.entry;
        eprintln!(
            "line {}: {} of {} {} imported; the collection has {}",
            e.line, s.added, e.quantity, s.line.name, s.owned
        );
    }
    let skipped = report.errors.len() + report.unresolved.len();
    eprintln!(
        "{} cards imported{}{}",
        report.cards_added,
        if skipped > 0 {
            format!(", {skipped} lines skipped")
        } else {
            String::new()
        },
        if report.inexact.is_empty() {
            String::new()
        } else {
            format!(", {} with a substitute printing", report.inexact.len())
        },
    );
}

/// "WUG", or "C" for colorless.
pub fn color_letters(mask: u8) -> String {
    let s: String = [
        (color::W, 'W'),
        (color::U, 'U'),
        (color::B, 'B'),
        (color::R, 'R'),
        (color::G, 'G'),
    ]
    .iter()
    .filter(|(bit, _)| mask & bit != 0)
    .map(|(_, c)| *c)
    .collect();
    if s.is_empty() { "C".to_string() } else { s }
}

/// `YYYY-MM-DD` (UTC) of a Unix ms timestamp.
pub fn date(ms: i64) -> String {
    // Howard Hinnant's civil_from_days.
    let z = ms.div_euclid(86_400_000) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// `$1.23`, or blank.
pub fn usd(v: Option<f64>) -> String {
    v.map(|v| format!("${v:.2}")).unwrap_or_default()
}

/// Clap's view of a quantity: at least 1.
pub fn parse_count(s: &str) -> std::result::Result<u32, String> {
    match s.parse::<u32>() {
        Ok(0) => Err("must be at least 1".into()),
        Ok(n) if n > decklist::MAX_QUANTITY => {
            Err(format!("must be at most {}", decklist::MAX_QUANTITY))
        }
        Ok(n) => Ok(n),
        Err(e) => Err(e.to_string()),
    }
}

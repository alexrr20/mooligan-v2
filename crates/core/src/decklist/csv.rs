//! Reading CSV card lists behind [`super::parse`]: the collection exports of
//! other apps, spreadsheets, and [`super::Style::Csv`]'s own.
//!
//! Every app writes about the same table with other headers, so columns go by
//! their names (see [`Column::of`]) and the ones without a use are ignored.
//! Checked with real exports of ManaBox, Moxfield, Dragon Shield, TCGplayer's
//! app and Delver Lens, and with the headers Archidekt, Deckbox, MTGGoldfish
//! and MTGO are known to write.

#[cfg(test)]
mod tests;

use super::parser::{MAX_QUANTITY, categories, header_board, is_set_code};
use super::{LineError, ParsedEntry, ParsedList};
use crate::model::{Board, Condition, Finish, text};
use crate::search;

/// What a column says about a card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Column {
    /// The name without what TCGplayer adds to it ("(Showcase)").
    PlainName,
    Name,
    Quantity,
    SetCode,
    SetName,
    /// A code in one app's files, a name in another's.
    Set,
    Number,
    Finish,
    Condition,
    Language,
    ScryfallId,
    Board,
    /// What the card is in the deck for, or its board: some apps have both in
    /// one column.
    Category,
    /// MTGO's: whether the card is in the sideboard.
    Sideboarded,
    Proxy,
    /// ManaBox's: `binder`, `deck` or `list`.
    BinderType,
}

impl Column {
    /// By its header, in any case and with any punctuation.
    fn of(header: &str) -> Option<Column> {
        Some(match text::fold(header).as_str() {
            "simplename" => Column::PlainName,
            "name" | "cardname" | "card" => Column::Name,
            "quantity" | "count" | "qty" | "quantityx" | "amount" => Column::Quantity,
            "setcode" | "editioncode" | "expansioncode" | "setid" => Column::SetCode,
            "setname" | "editionname" | "expansionname" | "expansion" => Column::SetName,
            "set" | "edition" => Column::Set,
            "collectornumber" | "collectorsnumber" | "cardnumber" | "number" | "collector" => {
                Column::Number
            }
            "foil" | "finish" | "printing" | "premium" => Column::Finish,
            "condition" | "cardcondition" => Column::Condition,
            "language" | "lang" => Column::Language,
            "scryfallid" => Column::ScryfallId,
            "board" | "section" => Column::Board,
            "category" | "categories" | "tags" => Column::Category,
            "sideboarded" => Column::Sideboarded,
            "proxy" => Column::Proxy,
            "bindertype" => Column::BinderType,
            _ => return None,
        })
    }
}

/// One record and the line it starts on.
struct Record {
    line: usize,
    cells: Vec<String>,
    /// A quote in it is never closed, so where its last cell ends isn't known.
    unclosed: bool,
}

/// The table's columns, and what else its header tells.
struct Header {
    columns: Vec<Option<Column>>,
    /// ManaBox and Dragon Shield grade like Cardmarket does, which has more
    /// grades and other names for them.
    cardmarket_grades: bool,
}

impl Header {
    /// `None` if this isn't the header of a card list: it takes a column for
    /// the card and another one.
    fn read(cells: &[String]) -> Option<Header> {
        let columns: Vec<Option<Column>> = cells.iter().map(|c| Column::of(c)).collect();
        let has = |of: &[Column]| columns.iter().flatten().any(|c| of.contains(c));
        let known = columns.iter().flatten().count();
        if known < 2 || !has(&[Column::Name, Column::PlainName, Column::ScryfallId]) {
            return None;
        }
        let cardmarket_grades = cells.iter().any(|c| {
            matches!(
                text::fold(c).as_str(),
                "manaboxid" | "bindertype" | "foldername"
            )
        });
        Some(Header {
            columns,
            cardmarket_grades,
        })
    }

    /// A record's cell, without the space around it; `None` if it's blank or
    /// there's no such column.
    fn get<'a>(&self, record: &'a Record, column: Column) -> Option<&'a str> {
        (self.columns.iter().zip(&record.cells))
            .filter(|(c, _)| **c == Some(column))
            .map(|(_, cell)| cell.trim())
            .find(|cell| !cell.is_empty())
    }

    fn has(&self, column: Column) -> bool {
        self.columns.contains(&Some(column))
    }
}

/// Whether `text` is a CSV card list, going by its header.
pub(super) fn is_csv(text: &str) -> bool {
    Header::read(&first_record(text).cells).is_some()
}

/// The list in `text`, `None` if it isn't a CSV one.
pub(super) fn parse(text: &str) -> Option<ParsedList> {
    // Before all of it is read: most lists aren't CSV.
    let header = Header::read(&first_record(text).cells)?;
    let (delimiter, body, skipped) = layout(text);
    let mut records = records(body, delimiter, skipped);
    records.next();
    let records: Vec<Record> = records.collect();
    // Lists are of cards to get or to trade, which are often in a binder too.
    let in_binder =
        |r: &Record| header.get(r, Column::BinderType).map(text::fold).as_deref() == Some("binder");
    let binders_only = records.iter().any(in_binder);

    let mut out = ParsedList::default();
    for record in &records {
        let read = if record.unclosed {
            Err("a quote isn't closed".to_string())
        } else if binders_only && !in_binder(record) {
            Err("not in a binder".to_string())
        } else {
            entry(&header, record)
        };
        match read {
            Ok(Some(entry)) => out.entries.push(entry),
            Ok(None) => {}
            Err(message) => out.errors.push(LineError {
                line: record.line,
                text: describe(&header, record),
                message,
            }),
        }
    }
    Some(out)
}

/// What to call a record that can't be read.
fn describe(header: &Header, record: &Record) -> String {
    match name(header, record) {
        Some(name) => name.to_string(),
        None => record.cells.join(", "),
    }
}

fn name<'a>(header: &Header, record: &'a Record) -> Option<&'a str> {
    (header.get(record, Column::PlainName)).or_else(|| header.get(record, Column::Name))
}

/// `Ok(None)` for a card there are no copies of, such as one that's only on
/// Deckbox's tradelist.
fn entry(header: &Header, record: &Record) -> Result<Option<ParsedEntry>, String> {
    let get = |column| header.get(record, column);
    let scryfall_id = get(Column::ScryfallId).map(str::to_ascii_lowercase);
    let name = match (name(header, record), &scryfall_id) {
        (Some(name), _) => name.to_string(),
        (None, Some(id)) => id.clone(),
        (None, None) => return Err("no card name".into()),
    };
    let quantity = match get(Column::Quantity) {
        Some(n) => quantity(n)?,
        None if header.has(Column::Quantity) => return Err("no quantity".into()),
        None => 1,
    };
    if quantity == 0 {
        return Ok(None);
    }
    if get(Column::Proxy).is_some_and(yes) {
        return Err("a proxy".into());
    }

    let either = get(Column::Set);
    let set_code = get(Column::SetCode)
        .or(either)
        .filter(|code| is_set_code(code))
        .map(str::to_ascii_lowercase);
    let set_name = get(Column::SetName).or(either).map(str::to_string);
    let listed = get(Column::Category);
    let board = match (get(Column::Board).or(listed)).and_then(header_board) {
        Some(board) => board,
        None if get(Column::Sideboarded).is_some_and(yes) => Board::Sideboard,
        None => Board::Main,
    };
    Ok(Some(ParsedEntry {
        line: record.line,
        board,
        quantity,
        name,
        set_code,
        set_name,
        collector_number: get(Column::Number).map(number),
        scryfall_id,
        finish: (header.has(Column::Finish)).then(|| finish(get(Column::Finish))),
        condition: get(Column::Condition).and_then(|c| condition(c, header.cardmarket_grades)),
        lang: get(Column::Language).and_then(language).map(str::to_string),
        categories: listed.map(categories).unwrap_or_default(),
    }))
}

/// `4`, or Delver Lens's `4x`.
fn quantity(cell: &str) -> Result<u32, String> {
    let digits = cell.trim_end_matches(['x', 'X']);
    // Spreadsheets may have turned it into a decimal number.
    let digits = digits.strip_suffix(".0").unwrap_or(digits);
    match digits.parse::<u64>() {
        Ok(n) if n <= u64::from(MAX_QUANTITY) => Ok(n as u32),
        Ok(_) => Err(format!("quantity is too large (at most {MAX_QUANTITY})")),
        Err(_) => Err(format!("“{cell}” isn't a quantity")),
    }
}

/// A collector number as Scryfall writes it: without the set's size
/// (MTGO's `146/249`) or zeros in front.
fn number(cell: &str) -> String {
    let number = cell.split('/').next().unwrap_or(cell).trim();
    let short = number.trim_start_matches('0');
    match short.starts_with(|c: char| c.is_ascii_digit()) {
        true => short.to_string(),
        false => number.to_string(),
    }
}

fn yes(cell: &str) -> bool {
    matches!(text::fold(cell).as_str(), "yes" | "true" | "1" | "y")
}

/// Blank is nonfoil, as in Moxfield's.
fn finish(cell: Option<&str>) -> Finish {
    let Some(cell) = cell else {
        return Finish::Nonfoil;
    };
    let value = text::fold(cell);
    if value.contains("etched") {
        Finish::Etched
    } else if yes(cell) || (value.contains("foil") && !matches!(&*value, "nonfoil" | "notfoil")) {
        // "Foil", and kinds of it like "Cold Foil".
        Finish::Foil
    } else {
        Finish::Nonfoil
    }
}

/// `None` if it's not a condition there is; the copies then count as near
/// mint, as in a list that doesn't say.
fn condition(cell: &str, cardmarket: bool) -> Option<Condition> {
    let value = text::fold(cell);
    let value = value.strip_suffix("foil").unwrap_or(&value);
    if cardmarket {
        // A step stricter than TCGplayer's.
        match value {
            "excellent" | "good" => return Some(Condition::LightlyPlayed),
            "lightplayed" => return Some(Condition::ModeratelyPlayed),
            "played" => return Some(Condition::HeavilyPlayed),
            _ => {}
        }
    }
    Some(match value {
        "mint" | "nearmint" | "m" | "nm" => Condition::NearMint,
        "lightlyplayed" | "lightplayed" | "slightlyplayed" | "goodlightlyplayed" | "excellent"
        | "good" | "lp" | "sp" | "ex" | "gd" => Condition::LightlyPlayed,
        "moderatelyplayed" | "played" | "mp" | "pl" => Condition::ModeratelyPlayed,
        "heavilyplayed" | "hp" => Condition::HeavilyPlayed,
        "damaged" | "poor" | "dmg" | "dm" | "d" | "po" => Condition::Damaged,
        _ => return None,
    })
}

/// Scryfall's code; `None` if it's not a language there is.
fn language(cell: &str) -> Option<&'static str> {
    let value = text::fold(cell);
    Some(match value.as_str() {
        "zhcn" => "zhs",
        "zhtw" => "zht",
        "ptbr" => "pt",
        "sp" => "es",
        value => return search::language(value),
    })
}

// ---------------------------------------------------------------------------
// The table

/// The delimiter, the text from the header on, and how many lines come before
/// that. Excel's `sep=;` line, which Dragon Shield writes, names the delimiter;
/// otherwise it's the one the first line has most of outside quotes.
fn layout(text: &str) -> (char, &str, usize) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let body = text.trim_start_matches(['\n', '\r']);
    let mut skipped = text[..text.len() - body.len()].matches('\n').count();
    let first = body.lines().next().unwrap_or("");
    let named = (first.trim().trim_matches('"'))
        .strip_prefix("sep=")
        .and_then(|d| d.chars().next());
    if let Some(delimiter) = named {
        let rest = body[first.len()..].trim_start_matches('\r');
        skipped += 1;
        return (delimiter, rest.strip_prefix('\n').unwrap_or(rest), skipped);
    }
    // Every other part is in quotes; a doubled quote just splits one in two.
    let count = |d| -> usize {
        first
            .split('"')
            .step_by(2)
            .map(|s| s.matches(d).count())
            .sum()
    };
    let delimiter = [',', ';', '\t']
        .into_iter()
        .rev()
        .max_by_key(|d| count(*d))
        .unwrap_or(',');
    (delimiter, body, skipped)
}

fn first_record(text: &str) -> Record {
    let (delimiter, body, skipped) = layout(text);
    // One that isn't CSV may open a quote that nothing closes.
    let line = body.lines().next().unwrap_or("");
    records(line, delimiter, skipped).next().unwrap_or(Record {
        line: 1,
        cells: Vec::new(),
        unclosed: false,
    })
}

/// The records of `text`, whose first line is number `skipped` + 1. Cells in
/// quotes can have delimiters, line breaks and doubled quotes in them. One
/// that's never closed ends with its line, so that it doesn't take the rest of
/// the text with it. Blank records are left out.
fn records(text: &str, delimiter: char, skipped: usize) -> impl Iterator<Item = Record> {
    let mut chars = text.chars().peekable();
    let mut line = skipped + 1;
    std::iter::from_fn(move || {
        loop {
            chars.peek()?;
            let mut record = Record {
                line,
                cells: Vec::new(),
                unclosed: false,
            };
            let mut cell = String::new();
            let mut quoted = false;
            // What follows the last opening quote, and its line.
            let mut opened = (chars.clone(), line);
            loop {
                match chars.next() {
                    None => {
                        record.unclosed = quoted;
                        break;
                    }
                    Some('"') if quoted => match chars.next_if_eq(&'"') {
                        Some(quote) => cell.push(quote),
                        None => {
                            quoted = false;
                            // One that closes on another line, in front of
                            // more text, is the opening quote of a later cell.
                            let ends = |c: &char| *c == delimiter || c.is_whitespace();
                            if line != opened.1 && !chars.peek().is_none_or(ends) {
                                record.unclosed = true;
                                break;
                            }
                        }
                    },
                    Some('"') if cell.trim().is_empty() => {
                        cell.clear();
                        quoted = true;
                        opened = (chars.clone(), line);
                    }
                    Some(c) if quoted => {
                        line += usize::from(c == '\n');
                        cell.push(c);
                    }
                    Some('\n') => {
                        line += 1;
                        break;
                    }
                    Some(c) if c == delimiter => record.cells.push(std::mem::take(&mut cell)),
                    Some(c) => cell.push(c),
                }
            }
            if record.unclosed {
                cell.truncate(cell.find('\n').unwrap_or(cell.len()));
                (chars, line) = opened;
                line += usize::from(chars.any(|c| c == '\n'));
            }
            record.cells.push(cell);
            if record.unclosed || record.cells.iter().any(|c| !c.trim().is_empty()) {
                return Some(record);
            }
        }
    })
}

/// Add a record to a CSV text, quoting the cells that need it.
pub(super) fn write_record<'a>(out: &mut String, cells: impl IntoIterator<Item = &'a str>) {
    for (i, cell) in cells.into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        if cell.contains(['"', ',', '\n', '\r']) {
            out.push('"');
            out.push_str(&cell.replace('"', "\"\""));
            out.push('"');
        } else {
            out.push_str(cell);
        }
    }
    out.push('\n');
}

//! Writing deck lists, behind [`super::export`].

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension as _};

use super::parser::header_board;
use super::resolver::front_face;
use super::{ExportEntry, Exported, arena_set_code, csv};
use crate::model::{Board, Condition, Finish};

/// A format of plain lines.
#[derive(Clone, Copy)]
pub(super) enum List {
    Arena,
    Mtgo,
    Archidekt,
    Moxfield,
}

/// The catalog data a line needs.
struct Printing {
    id: String,
    name: String,
    layout: String,
    set_code: String,
    set_name: String,
    collector_number: String,
}

/// One section of the output: a header (Arena) and its lines.
struct Section {
    header: &'static str,
    /// Between the quantity and the rest of a line.
    times: &'static str,
    /// Line text without the quantity, and the quantity. Lines that come
    /// out identical are merged (MTGO lists two printings as one name).
    lines: Vec<(String, u32)>,
    index: HashMap<String, usize>,
}

impl Section {
    fn new(header: &'static str) -> Self {
        Self {
            header,
            times: " ",
            lines: Vec::new(),
            index: HashMap::new(),
        }
    }

    fn add(&mut self, text: String, quantity: u32) {
        match self.index.get(&text) {
            Some(&i) => self.lines[i].1 = self.lines[i].1.saturating_add(quantity),
            None => {
                self.index.insert(text.clone(), self.lines.len());
                self.lines.push((text, quantity));
            }
        }
    }

    fn write(&self, out: &mut String) {
        for (text, quantity) in &self.lines {
            out.push_str(&format!("{quantity}{}{text}\n", self.times));
        }
    }
}

pub(super) fn list(
    conn: &Connection,
    name: Option<&str>,
    entries: &[ExportEntry],
    style: List,
) -> rusqlite::Result<Exported> {
    let mut sections = match style {
        List::Arena | List::Moxfield => vec![
            Section::new("Commander"),
            Section::new("Companion"),
            Section::new("Deck"),
            Section::new("Sideboard"),
            Section::new("Maybeboard"),
        ],
        // Main deck; then the sideboard: commander, companion, the rest.
        List::Mtgo => vec![
            Section::new(""),
            Section::new(""),
            Section::new(""),
            Section::new(""),
        ],
        List::Archidekt => vec![Section {
            times: "x ",
            ..Section::new("")
        }],
    };
    let mut missing = Missing::default();
    for e in entries {
        let Some(section) = section_index(style, e.board) else {
            continue;
        };
        if e.quantity == 0 {
            continue;
        }
        if let Some(p) = missing.unless(e, printing(conn, e)?) {
            sections[section].add(line_text(&p, e, style), e.quantity);
        }
    }

    let mut text = String::new();
    match style {
        List::Arena | List::Moxfield => {
            if let Some(name) = name.map(one_line).filter(|n| !n.is_empty()) {
                text.push_str(&format!("About\nName {name}\n"));
            }
            for s in sections.iter().filter(|s| !s.lines.is_empty()) {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(s.header);
                text.push('\n');
                s.write(&mut text);
            }
        }
        List::Archidekt => sections.iter().for_each(|s| s.write(&mut text)),
        List::Mtgo => {
            // Main deck, blank line, sideboard.
            let (main, side) = sections.split_at(1);
            main.iter().for_each(|s| s.write(&mut text));
            if side.iter().any(|s| !s.lines.is_empty()) {
                text.push('\n');
                side.iter().for_each(|s| s.write(&mut text));
            }
        }
    }
    Ok(Exported {
        text,
        missing: missing.0,
    })
}

/// [`super::Style::Csv`].
pub(super) fn table(conn: &Connection, entries: &[ExportEntry]) -> rusqlite::Result<Exported> {
    type Cell = fn(&ExportEntry, &Printing) -> String;
    let mut columns: Vec<(&str, Cell)> = vec![
        ("Name", |_, p| p.name.clone()),
        ("Set code", |_, p| p.set_code.to_uppercase()),
        ("Set name", |_, p| p.set_name.clone()),
        ("Collector number", |_, p| p.collector_number.clone()),
        ("Foil", |e, _| finish_word(e.finish).into()),
    ];
    if entries.iter().any(|e| e.condition.is_some()) {
        columns.push(("Condition", |e, _| {
            e.condition.map_or("", condition_words).into()
        }));
    }
    if entries.iter().any(|e| e.lang.is_some()) {
        columns.push(("Language", |e, _| e.lang.clone().unwrap_or_default()));
    }
    if entries.iter().any(|e| e.board != Board::Main) {
        columns.push(("Board", |e, _| e.board.display_name().into()));
    }
    if entries.iter().any(|e| !e.categories.is_empty()) {
        columns.push(("Categories", |e, _| e.categories.join(", ")));
    }
    columns.push(("Scryfall ID", |_, p| p.id.clone()));

    let mut rows = Section::new("");
    let mut missing = Missing::default();
    for e in entries.iter().filter(|e| e.quantity > 0) {
        if let Some(p) = missing.unless(e, printing(conn, e)?) {
            let mut row = String::new();
            let cells: Vec<String> = columns.iter().map(|(_, cell)| cell(e, &p)).collect();
            csv::write_record(&mut row, cells.iter().map(String::as_str));
            rows.add(row, e.quantity);
        }
    }

    let mut text = String::new();
    let headers = columns.iter().map(|(header, _)| *header);
    csv::write_record(&mut text, std::iter::once("Quantity").chain(headers));
    for (row, quantity) in &rows.lines {
        text.push_str(&format!("{quantity},{row}"));
    }
    Ok(Exported {
        text,
        missing: missing.0,
    })
}

/// ManaBox's words, which others understand too.
fn finish_word(finish: Option<Finish>) -> &'static str {
    match finish.unwrap_or_default() {
        Finish::Nonfoil => "normal",
        Finish::Foil => "foil",
        Finish::Etched => "etched",
    }
}

/// TCGplayer's words.
fn condition_words(condition: Condition) -> &'static str {
    match condition {
        Condition::NearMint => "Near Mint",
        Condition::LightlyPlayed => "Lightly Played",
        Condition::ModeratelyPlayed => "Moderately Played",
        Condition::HeavilyPlayed => "Heavily Played",
        Condition::Damaged => "Damaged",
    }
}

/// The printings that aren't in the catalog, each once.
#[derive(Default)]
struct Missing(Vec<String>);

impl Missing {
    /// `found`, noting it if there's none.
    fn unless(&mut self, e: &ExportEntry, found: Option<Printing>) -> Option<Printing> {
        if found.is_none() && !self.0.contains(&e.card_id) {
            self.0.push(e.card_id.clone());
        }
        found
    }
}

/// Where `board` goes in `style`'s sections, `None` to leave it out.
/// MTGO has only a main deck and a sideboard: the commander and companion
/// go first in the sideboard (as MTGO's own export does), the maybeboard
/// nowhere. Arena's sections are in [`Board::ALL`] order. Archidekt has one list,
/// whose lines name their board.
fn section_index(style: List, board: Board) -> Option<usize> {
    match style {
        List::Archidekt => Some(0),
        List::Arena | List::Moxfield => Some(match board {
            Board::Commander => 0,
            Board::Companion => 1,
            Board::Main => 2,
            Board::Sideboard => 3,
            Board::Maybe => 4,
        }),
        List::Mtgo => match board {
            Board::Main => Some(0),
            Board::Commander => Some(1),
            Board::Companion => Some(2),
            Board::Sideboard => Some(3),
            Board::Maybe => None,
        },
    }
}

/// The entry's printing, or its card's default printing when the printing
/// left the catalog.
fn printing(conn: &Connection, e: &ExportEntry) -> rusqlite::Result<Option<Printing>> {
    if let Some(p) = printing_by_id(conn, &e.card_id)? {
        return Ok(Some(p));
    }
    match crate::search::default_printing(conn, &e.oracle_id)? {
        Some(id) => printing_by_id(conn, &id),
        None => Ok(None),
    }
}

fn printing_by_id(conn: &Connection, id: &str) -> rusqlite::Result<Option<Printing>> {
    conn.prepare_cached(
        "SELECT id, name, layout, set_code, set_name, collector_number FROM cards WHERE id = ?1",
    )?
    .query_row([id], |r| {
        Ok(Printing {
            id: r.get(0)?,
            name: r.get(1)?,
            layout: r.get(2)?,
            set_code: r.get(3)?,
            set_name: r.get(4)?,
            collector_number: r.get(5)?,
        })
    })
    .optional()
}

/// A line after its quantity.
fn line_text(p: &Printing, e: &ExportEntry, style: List) -> String {
    if let List::Mtgo = style {
        return mtgo_name(p);
    }
    let name = arena_name(&p.layout, &p.name);
    let (set, number) = (&p.set_code, &p.collector_number);
    let mut line = match style {
        List::Arena => format!("{name} ({}) {number}", arena_set_code(set).to_uppercase()),
        List::Moxfield => format!("{name} ({}) {number}", set.to_uppercase()),
        List::Archidekt | List::Mtgo => format!("{name} ({set}) {number}"),
    };
    line.push_str(match e.finish {
        Some(Finish::Foil) => " *F*",
        Some(Finish::Etched) => " *E*",
        Some(Finish::Nonfoil) | None => "",
    });
    // Named like a board, it would put the card on that.
    let categories = || (e.categories.iter()).filter(|c| header_board(c).is_none());
    match style {
        List::Archidekt => {
            let board = match e.board {
                Board::Main => None,
                Board::Commander => Some("Commander{top}"),
                Board::Companion => Some("Companion"),
                Board::Sideboard => Some("Sideboard"),
                Board::Maybe => Some("Maybeboard{noDeck}{noPrice}"),
            };
            let all: Vec<&str> = (board.into_iter())
                .chain(categories().map(String::as_str))
                .collect();
            if !all.is_empty() {
                line.push_str(&format!(" [{}]", all.join(",")));
            }
        }
        List::Moxfield => {
            for category in categories() {
                line.push_str(&format!(" #{category}"));
            }
        }
        List::Arena | List::Mtgo => {}
    }
    line
}

/// Cards whose halves are both on the card's face, so both are its name.
fn is_split(layout: &str) -> bool {
    matches!(layout, "split" | "aftermath")
}

/// Arena names split cards (and rooms, which are split cards) in full,
/// `Fire // Ice`, and every other multi-part card (double-faced, adventure,
/// flip, prepare) by its front face.
pub(super) fn arena_name(layout: &str, name: &str) -> String {
    if is_split(layout) {
        name.to_string()
    } else {
        front_face(name).to_string()
    }
}

/// MTGO writes split cards as `Fire/Ice` and other multi-part cards by
/// their front face.
fn mtgo_name(p: &Printing) -> String {
    if is_split(&p.layout) {
        p.name.replace(" // ", "/")
    } else {
        front_face(&p.name).to_string()
    }
}

/// A deck name on one line (a newline would end the `Name` header).
fn one_line(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ")
}

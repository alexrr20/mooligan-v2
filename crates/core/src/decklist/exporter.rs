//! Writing deck lists, behind [`super::export`].

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension as _};

use super::resolver::front_face;
use super::{ExportEntry, Exported, Style, arena_set_code};
use crate::model::{Board, Finish};

/// The catalog data a line needs.
struct Printing {
    name: String,
    layout: String,
    set_code: String,
    collector_number: String,
}

/// One section of the output: a header (Arena) and its lines.
struct Section {
    header: &'static str,
    /// Line text without the quantity, and the quantity. Lines that come
    /// out identical are merged (MTGO lists two printings as one name).
    lines: Vec<(String, u32)>,
    index: HashMap<String, usize>,
}

impl Section {
    fn new(header: &'static str) -> Self {
        Self {
            header,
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
            out.push_str(&format!("{quantity} {text}\n"));
        }
    }
}

pub(super) fn export(
    conn: &Connection,
    name: Option<&str>,
    entries: &[ExportEntry],
    style: Style,
) -> rusqlite::Result<Exported> {
    let mut sections = match style {
        Style::Arena => vec![
            Section::new("Commander"),
            Section::new("Companion"),
            Section::new("Deck"),
            Section::new("Sideboard"),
            Section::new("Maybeboard"),
        ],
        // Main deck; then the sideboard: commander, companion, the rest.
        Style::Mtgo => vec![
            Section::new(""),
            Section::new(""),
            Section::new(""),
            Section::new(""),
        ],
    };
    let mut missing = Vec::new();
    for e in entries {
        let Some(section) = section_index(style, e.board) else {
            continue;
        };
        if e.quantity == 0 {
            continue;
        }
        let Some(p) = printing(conn, e)? else {
            if !missing.contains(&e.card_id) {
                missing.push(e.card_id.clone());
            }
            continue;
        };
        sections[section].add(line_text(&p, e.finish, style), e.quantity);
    }

    let mut text = String::new();
    match style {
        Style::Arena => {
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
        Style::Mtgo => {
            // Main deck, blank line, sideboard.
            let (main, side) = sections.split_at(1);
            main.iter().for_each(|s| s.write(&mut text));
            if side.iter().any(|s| !s.lines.is_empty()) {
                text.push('\n');
                side.iter().for_each(|s| s.write(&mut text));
            }
        }
    }
    Ok(Exported { text, missing })
}

/// Where `board` goes in `style`'s sections, `None` to leave it out.
/// MTGO has only a main deck and a sideboard: the commander and companion
/// go first in the sideboard (as MTGO's own export does), the maybeboard
/// nowhere. Arena's sections are in [`Board::ALL`] order.
fn section_index(style: Style, board: Board) -> Option<usize> {
    match style {
        Style::Arena => Some(match board {
            Board::Commander => 0,
            Board::Companion => 1,
            Board::Main => 2,
            Board::Sideboard => 3,
            Board::Maybe => 4,
        }),
        Style::Mtgo => match board {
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
    conn.prepare_cached("SELECT name, layout, set_code, collector_number FROM cards WHERE id = ?1")?
        .query_row([id], |r| {
            Ok(Printing {
                name: r.get(0)?,
                layout: r.get(1)?,
                set_code: r.get(2)?,
                collector_number: r.get(3)?,
            })
        })
        .optional()
}

/// A line after its quantity.
fn line_text(p: &Printing, finish: Option<Finish>, style: Style) -> String {
    match style {
        Style::Arena => {
            let finish = match finish {
                Some(Finish::Foil) => " *F*",
                Some(Finish::Etched) => " *E*",
                Some(Finish::Nonfoil) | None => "",
            };
            format!(
                "{} ({}) {}{finish}",
                arena_name(p),
                arena_set_code(&p.set_code).to_uppercase(),
                p.collector_number
            )
        }
        Style::Mtgo => mtgo_name(p),
    }
}

/// Cards whose halves are both on the card's face, so both are its name.
fn is_split(layout: &str) -> bool {
    matches!(layout, "split" | "aftermath")
}

/// Arena names split cards (and rooms, which are split cards) in full,
/// `Fire // Ice`, and every other multi-part card (double-faced, adventure,
/// flip, prepare) by its front face.
fn arena_name(p: &Printing) -> String {
    if is_split(&p.layout) {
        p.name.clone()
    } else {
        front_face(&p.name).to_string()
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

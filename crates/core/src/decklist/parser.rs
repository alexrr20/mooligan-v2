//! Line-by-line deck list parser behind [`super::parse`].
//!
//! Each line is one of: blank, a comment (`//`, `#`), a section header, an
//! Arena `Name …` line inside `About`, or a card line. The parser keeps the
//! current board and switches it on headers; without any board header, the
//! first blank line after cards switches to the sideboard (MTGO).

use crate::category;
use crate::model::{Board, Finish};

use super::{LineError, ParsedEntry, ParsedList};

/// Larger quantities are rejected as typos (`40000 Forest`) or numbers that
/// aren't quantities. Generous enough for collection imports of basics and
/// for "any number of" cards (Relentless Rats).
pub const MAX_QUANTITY: u32 = 9_999;

/// What a header line means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Header {
    /// Arena's `About` block, which holds `Name …`.
    About,
    Board(Board),
}

#[derive(Debug)]
struct State {
    board: Board,
    /// A board header was seen: blank lines no longer start the sideboard.
    explicit_sections: bool,
    /// Inside Arena's `About` block.
    in_about: bool,
    /// A card line was read since the last board change.
    cards_in_section: bool,
}

pub(super) fn parse(text: &str) -> ParsedList {
    let mut out = ParsedList::default();
    let mut st = State {
        board: Board::Main,
        explicit_sections: false,
        in_about: false,
        cards_in_section: false,
    };
    // `lines()` splits on `\n` and drops a trailing `\r`; trimming handles
    // stray `\r`s and whitespace anywhere else. A BOM (Windows editors)
    // would otherwise stick to the first quantity.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for (i, raw) in text.lines().enumerate() {
        read_line(&mut out, &mut st, i + 1, raw.trim());
    }
    out
}

fn read_line(out: &mut ParsedList, st: &mut State, line: usize, text: &str) {
    if text.is_empty() {
        blank_line(st);
        return;
    }
    if let Some(comment) = text.strip_prefix("//").or_else(|| text.strip_prefix('#')) {
        // Moxfield and others write section headers as comments
        // (`// Sideboard`); anything else is a real comment.
        if let Some(h) = header(comment) {
            enter(st, h);
        }
        return;
    }
    if let Some(h) = header(text) {
        enter(st, h);
        return;
    }
    if st.in_about {
        if let Some(name) = about_name(text) {
            if !name.is_empty() {
                out.name = Some(name.to_string());
            }
            return;
        }
        // Not an About line: the list started without a section header.
        st.in_about = false;
    }
    // `Creatures (20)`-style category headers (TappedOut, Goldfish): the
    // cards under them are main deck unless the category names a board.
    if let Some(h) = category_header(text) {
        enter(st, h);
        return;
    }
    match card_line(text, st.board) {
        Ok(Some(entry)) => {
            st.cards_in_section = true;
            out.entries.push(ParsedEntry { line, ..entry });
        }
        Ok(None) => {}
        Err(message) => out.errors.push(LineError {
            line,
            text: text.to_string(),
            message,
        }),
    }
}

fn blank_line(st: &mut State) {
    st.in_about = false;
    if !st.cards_in_section {
        return;
    }
    match st.board {
        // MTGO: main deck, blank line, sideboard.
        Board::Main if !st.explicit_sections => switch(st, Board::Sideboard),
        // A commander or companion block is a line or two; a blank line
        // after it goes back to the deck (lists that give `Commander` but
        // no `Deck` header).
        Board::Commander | Board::Companion => switch(st, Board::Main),
        _ => {}
    }
}

fn enter(st: &mut State, h: Header) {
    match h {
        Header::About => st.in_about = true,
        Header::Board(b) => {
            st.in_about = false;
            st.explicit_sections = true;
            switch(st, b);
        }
    }
}

fn switch(st: &mut State, board: Board) {
    st.board = board;
    st.cards_in_section = false;
}

/// `text` as a section header: case-insensitive, optional trailing `:` and
/// card count (`Sideboard (15)`, `Deck: 60`).
fn header(text: &str) -> Option<Header> {
    let t = text.trim().trim_end_matches(':').trim_end();
    let t = strip_count(t).trim_end_matches(':').trim_end();
    header_word(t)
}

/// The board a category such as `Commander{top}` or `Sideboard,Ramp` names.
pub(crate) fn header_board(category: &str) -> Option<Board> {
    match header_word(category.split(['{', ',', ';']).next()?)? {
        Header::Board(board) => Some(board),
        Header::About => None,
    }
}

/// The categories in a list of them such as `Ramp{noDeck},Lands matter`. The
/// names of boards aren't any: see [`header_board`] for those.
pub(super) fn categories(list: &str) -> Vec<String> {
    (list.split([',', ';', '#']))
        .filter_map(|c| category::name(c.split('{').next()?))
        .filter(|name| header_word(name).is_none())
        .collect()
}

fn header_word(word: &str) -> Option<Header> {
    let w = word.trim().to_lowercase();
    let w: String = w.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(match w.as_str() {
        "about" => Header::About,
        "deck" | "main" | "maindeck" | "main deck" | "mainboard" | "main board" => {
            Header::Board(Board::Main)
        }
        "sideboard" | "side board" | "side" | "sb" => Header::Board(Board::Sideboard),
        "commander" | "commanders" => Header::Board(Board::Commander),
        "companion" | "companions" => Header::Board(Board::Companion),
        "maybeboard" | "maybe board" | "maybe" | "considering" => Header::Board(Board::Maybe),
        _ => return None,
    })
}

/// Drop a trailing card count: `Sideboard (15)` → `Sideboard`,
/// `Deck 60` → `Deck`. Only digits count, so `Lightning Bolt (M10)` keeps
/// its set.
fn strip_count(t: &str) -> &str {
    if let Some(inner) = t.strip_suffix(')')
        && let Some(open) = inner.rfind('(')
        && is_digits(&inner[open + 1..])
    {
        return t[..open].trim_end();
    }
    match t.rsplit_once(char::is_whitespace) {
        Some((head, n)) if is_digits(n) => head.trim_end(),
        _ => t,
    }
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// A quantity-less `Word (N)` line: a category heading like
/// `Creatures (20)`. Categories that aren't boards mean the main deck.
fn category_header(text: &str) -> Option<Header> {
    let inner = text.strip_suffix(')')?;
    let open = inner.rfind('(')?;
    if !is_digits(&inner[open + 1..]) || text.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let word = inner[..open].trim();
    if word.is_empty() {
        return None;
    }
    Some(header_word(word).unwrap_or(Header::Board(Board::Main)))
}

/// `Name Mono-Red Aggro` → `Mono-Red Aggro`.
fn about_name(text: &str) -> Option<&str> {
    let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    word.eq_ignore_ascii_case("name").then(|| rest.trim())
}

/// Parse a card line (`SB: 4x Lightning Bolt (M10) 146 *F*`). `Ok(None)`
/// for lines that turn out to carry nothing.
fn card_line(text: &str, board: Board) -> Result<Option<ParsedEntry>, String> {
    let (board, rest) = board_prefix(text).unwrap_or((board, text));
    let rest = rest.trim();
    if rest.is_empty() {
        return Ok(None);
    }
    let (quantity, rest) = quantity(rest)?;
    let mut card = CardText {
        board,
        finish: None,
        categories: Vec::new(),
    };
    let rest = card.strip_markers(rest);
    let (name, set_code, collector_number) = split_printing(rest);
    // Markers may also sit between the name and the printing.
    let name = card.strip_markers(name).trim();
    if name.is_empty() {
        return Err("missing card name".into());
    }
    if set_code.is_none() {
        // `1 Lightning Bolt [M10]`, as some write the set.
        card.categories.retain(|c| !could_be_set(c));
    }
    Ok(Some(ParsedEntry {
        line: 0,
        board: card.board,
        quantity,
        name: name.to_string(),
        set_code,
        collector_number,
        finish: card.finish,
        categories: card.categories,
        ..ParsedEntry::default()
    }))
}

/// A one-line board prefix: `SB: 2 Duress`, `Sideboard: 2 Duress`,
/// `Commander: 1 Krenko`. The prefix must name a board, so `Circle of
/// Protection: Red` stays a card name.
fn board_prefix(text: &str) -> Option<(Board, &str)> {
    let (head, rest) = text.split_once(':')?;
    match header_word(head)? {
        Header::Board(b) => Some((b, rest)),
        Header::About => None,
    }
}

/// Leading `4`, `4x` or `4 x`; a line without one is a single card.
fn quantity(text: &str) -> Result<(u32, &str), String> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return Ok((1, text));
    }
    let after = &text[digits..];
    let after = after
        .strip_prefix(['x', 'X'])
        .filter(|r| r.is_empty() || r.starts_with(char::is_whitespace))
        .unwrap_or(after);
    if !(after.is_empty() || after.starts_with(char::is_whitespace)) {
        // `40K …`-like: digits that are part of the name.
        return Ok((1, text));
    }
    let n: u32 = match text[..digits].parse() {
        Ok(n) => n,
        Err(_) => return Err(format!("quantity is too large (at most {MAX_QUANTITY})")),
    };
    if n == 0 {
        return Err("quantity must be at least 1".into());
    }
    if n > MAX_QUANTITY {
        return Err(format!("quantity is too large (at most {MAX_QUANTITY})"));
    }
    let after = after.trim_start();
    // `4 x Lightning Bolt`.
    let after = match after.split_once(char::is_whitespace) {
        Some((x, rest)) if x.eq_ignore_ascii_case("x") => rest.trim_start(),
        _ => after,
    };
    Ok((n, after))
}

/// What trailing markers on a card line say.
struct CardText {
    board: Board,
    finish: Option<Finish>,
    categories: Vec<String>,
}

impl CardText {
    /// Strip trailing markers, remembering what they mean: `*F*` / `*E*`
    /// finishes, TappedOut's `*CMDR*`, other `*…*` flags; Archidekt's
    /// `[Category{…},…]` (the first may be a board) and `^Label,#color^`;
    /// Moxfield's `#Tag`.
    fn strip_markers<'a>(&mut self, mut text: &'a str) -> &'a str {
        loop {
            text = text.trim_end();
            let Some((rest, marker)) = trailing_group(text) else {
                return text;
            };
            self.apply(marker);
            text = rest;
        }
    }

    fn apply(&mut self, marker: Marker<'_>) {
        match marker {
            Marker::Star(m) => match m.to_ascii_lowercase().as_str() {
                "f" => self.finish = Some(Finish::Foil),
                "e" => self.finish = Some(Finish::Etched),
                "cmdr" => self.board = Board::Commander,
                _ => {}
            },
            Marker::Category(c) => {
                if let Some(b) = header_board(c) {
                    self.board = b;
                }
                self.categories.extend(categories(c));
            }
            // `#!` are those of all the user's decks. With a space it's a
            // comment.
            Marker::Tag(tag) if !tag.starts_with(char::is_whitespace) => {
                let tag = tag.strip_prefix('!').unwrap_or(tag);
                self.categories.extend(categories(tag));
            }
            Marker::Tag(_) | Marker::Label => {}
        }
    }
}

enum Marker<'a> {
    /// `*F*` → `F`.
    Star(&'a str),
    /// `[Ramp]` → `Ramp`.
    Category(&'a str),
    /// `#Ramp` → `Ramp`.
    Tag(&'a str),
    /// `^Have,#37d67a^`.
    Label,
}

/// Split a trailing marker group off `text` (already trimmed at the end).
fn trailing_group(text: &str) -> Option<(&str, Marker<'_>)> {
    let star = |inner: &str| !inner.is_empty() && inner.len() <= 8 && !inner.contains(' ');
    if let Some(inner) = text.strip_suffix('*')
        && let Some(open) = inner.rfind('*')
        && star(&inner[open + 1..])
    {
        return Some((&text[..open], Marker::Star(&inner[open + 1..])));
    }
    if let Some(inner) = text.strip_suffix(']')
        && let Some(open) = inner.rfind('[')
    {
        return Some((&text[..open], Marker::Category(&inner[open + 1..])));
    }
    if let Some(inner) = text.strip_suffix('^')
        && let Some(open) = inner.rfind('^')
    {
        return Some((&text[..open], Marker::Label));
    }
    // No card has one in its name.
    let (rest, tag) = text.rsplit_once('#')?;
    Some((rest, Marker::Tag(tag)))
}

/// Split `Name (SET) 123` / `Name (SET)` into its parts. The set code is
/// lowercased. Parentheses that don't hold a set code stay in the name:
/// `B.F.M. (Big Furry Monster)`, `Erase (Not the Urza's Legacy One)`.
fn split_printing(text: &str) -> (&str, Option<String>, Option<String>) {
    let text = text.trim_end();
    let none = (text, None, None);
    let Some(open) = text.rfind('(') else {
        return none;
    };
    let after = &text[open + 1..];
    let Some(close) = after.find(')') else {
        return none;
    };
    let code = &after[..close];
    let number = after[close + 1..].trim();
    let name = text[..open].trim_end();
    if !is_set_code(code)
        || name.is_empty()
        || number.contains(|c: char| c.is_whitespace() || c == '(' || c == ')')
    {
        return none;
    }
    let number = (!number.is_empty()).then(|| number.to_string());
    (name, Some(code.to_ascii_lowercase()), number)
}

/// Whether someone may have meant a set by this category.
fn could_be_set(category: &str) -> bool {
    let digits = category.bytes().any(|b| b.is_ascii_digit());
    (category.len() == 3 || (digits && category.len() <= 5))
        && category
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// Set codes are short and alphanumeric, with at least one letter (`m10`,
/// `2xm`, `plst`; MTGO's `CON_`). All-digit `(20)` is a count, not a set.
pub(super) fn is_set_code(code: &str) -> bool {
    (1..=8).contains(&code.len())
        && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && code.bytes().any(|b| b.is_ascii_alphabetic())
}

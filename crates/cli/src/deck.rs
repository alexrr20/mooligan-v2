//! `mooligan deck …`

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Subcommand, ValueEnum};
use mooligan_core::decklist::{self, Style};
use mooligan_core::decks::shopping::{self, Cart};
use mooligan_core::decks::{self, Deck, DeckCard, DeckList, DeckUpdate, Slot};
use mooligan_core::legality::{self, Issue};
use mooligan_core::model::{Board, Finish, Marketplace, format};
use rusqlite::Connection;

use crate::common::{
    color_letters, date, parse_count, print_report, read_list, resolve_card, write_output,
};

#[derive(Subcommand)]
pub enum DeckCommand {
    /// List decks, most recently updated first.
    List,
    /// Create an empty deck.
    New {
        name: String,
        /// Format key (standard, modern, commander, …).
        #[arg(long)]
        format: Option<String>,
    },
    /// Show a deck's cards and legality.
    Show {
        /// Deck id, unambiguous id prefix, or name.
        deck: String,
    },
    /// Create a deck from an Arena/MTGO deck list, a CSV, or a link to a deck
    /// on Archidekt or Scryfall.
    Import {
        /// Deck list file, `-` for stdin, or a link.
        file: String,
        /// Deck name (default: the deck's own name, else the file name).
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        format: Option<String>,
    },
    /// Write a deck as an Arena or MTGO deck list, or a CSV.
    Export {
        /// Deck id, unambiguous id prefix, or name.
        deck: String,
        #[arg(long, value_enum, default_value_t = StyleArg::Arena)]
        style: StyleArg,
        /// Mark foil (`*F*`) and etched (`*E*`) cards, for deck sites. MTG
        /// Arena doesn't take these. Not in MTGO lists; always in a CSV.
        #[arg(long)]
        finishes: bool,
        /// Output file (default: stdout).
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Add copies of a card: a Scryfall printing id or a name, optionally
    /// `"Name (SET) 123"`.
    Add {
        /// Deck id, unambiguous id prefix, or name.
        deck: String,
        /// Scryfall printing id, card name, or "Name (SET) 123".
        card: String,
        #[arg(short = 'n', long = "count", default_value_t = 1, value_parser = parse_count)]
        count: u32,
        #[arg(long, value_enum, default_value_t = BoardArg::Main)]
        board: BoardArg,
        /// In foil. So does a `*F*` after the card.
        #[arg(long)]
        foil: bool,
        /// In etched foil. So does a `*E*` after the card.
        #[arg(long, conflicts_with = "foil")]
        etched: bool,
    },
    /// Remove copies of a card (any printing of it, unless one is named).
    Remove {
        /// Deck id, unambiguous id prefix, or name.
        deck: String,
        /// Scryfall printing id, card name, or "Name (SET) 123".
        card: String,
        #[arg(short = 'n', long = "count", default_value_t = 1, value_parser = parse_count,
              conflicts_with = "all")]
        count: u32,
        /// Remove every copy.
        #[arg(long)]
        all: bool,
        #[arg(long, value_enum, default_value_t = BoardArg::Main)]
        board: BoardArg,
    },
    /// List the cards you don't have enough copies of, and a link to buy them.
    Missing {
        /// Deck id, unambiguous id prefix, or name.
        deck: String,
        /// Where to buy.
        #[arg(long, value_enum, default_value_t = MarketArg::Tcgplayer)]
        market: MarketArg,
        /// Basic lands too.
        #[arg(long)]
        basics: bool,
    },
    /// List the tokens, emblems and other extras a deck's cards make or use.
    Tokens {
        /// Deck id, unambiguous id prefix, or name.
        deck: String,
    },
    /// Check a deck's legality (exit code 1 when it isn't legal).
    Check {
        /// Deck id, unambiguous id prefix, or name.
        deck: String,
        /// Check against this format instead of the deck's own.
        #[arg(long)]
        format: Option<String>,
    },
    /// Rename a deck.
    Rename {
        /// Deck id, unambiguous id prefix, or name.
        deck: String,
        name: String,
    },
    /// Set a deck's format (`none` clears it).
    Format {
        /// Deck id, unambiguous id prefix, or name.
        deck: String,
        /// Format key (standard, modern, commander, …) or `none`.
        format: String,
    },
    /// Delete a deck.
    Delete {
        /// Deck id, unambiguous id prefix, or name.
        deck: String,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum StyleArg {
    Arena,
    Mtgo,
    Csv,
}

impl From<StyleArg> for Style {
    fn from(s: StyleArg) -> Style {
        match s {
            StyleArg::Arena => Style::Arena,
            StyleArg::Mtgo => Style::Mtgo,
            StyleArg::Csv => Style::Csv,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub enum MarketArg {
    Tcgplayer,
    Cardmarket,
}

impl From<MarketArg> for Marketplace {
    fn from(m: MarketArg) -> Marketplace {
        match m {
            MarketArg::Tcgplayer => Marketplace::TcgPlayer,
            MarketArg::Cardmarket => Marketplace::Cardmarket,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub enum BoardArg {
    Main,
    #[value(alias = "sideboard")]
    Side,
    Commander,
    Companion,
    #[value(alias = "maybeboard")]
    Maybe,
}

impl From<BoardArg> for Board {
    fn from(b: BoardArg) -> Board {
        match b {
            BoardArg::Main => Board::Main,
            BoardArg::Side => Board::Sideboard,
            BoardArg::Commander => Board::Commander,
            BoardArg::Companion => Board::Companion,
            BoardArg::Maybe => Board::Maybe,
        }
    }
}

pub fn run(conn: &Connection, cmd: &DeckCommand) -> Result<ExitCode> {
    match cmd {
        DeckCommand::List => list(conn)?,
        DeckCommand::New { name, format } => {
            let deck = decks::create_deck(conn, name, format.as_deref())?;
            println!("created {} {}", deck.id, describe(&deck));
        }
        DeckCommand::Show { deck } => show(conn, &find_deck(conn, deck)?)?,
        DeckCommand::Import { file, name, format } => {
            let list = read_list(file)?;
            let text = list.text;
            let format = format.as_deref().or(list.format);
            // The list's own name wins over the file name.
            let name = name.clone().or(list.name).or_else(|| {
                if decklist::parse(&text).name.is_some() || file == "-" {
                    None
                } else {
                    std::path::Path::new(file)
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                }
            });
            let (deck, report) = decks::import_text(conn, name.as_deref(), &text, format)
                .with_context(|| format!("importing {file}"))?;
            print_report(&report);
            println!("created {} {}", deck.id, describe(&deck));
        }
        DeckCommand::Export {
            deck,
            style,
            finishes,
            output,
        } => {
            let deck = find_deck(conn, deck)?;
            let exported = decks::export_text(conn, &deck.id, (*style).into(), *finishes)?;
            for id in &exported.missing {
                eprintln!("warning: card {id} is no longer in the catalog; left out");
            }
            write_output(output.as_deref(), &exported.text)?;
        }
        DeckCommand::Add {
            deck,
            card,
            count,
            board,
            foil,
            etched,
        } => {
            let deck = find_deck(conn, deck)?;
            let card = resolve_card(conn, card)?;
            let board = Board::from(*board);
            let delta = i32::try_from(*count)?;
            let slot = Slot {
                finish: match (foil, etched) {
                    (true, _) => Some(Finish::Foil),
                    (_, true) => Some(Finish::Etched),
                    _ => card.finish,
                },
                ..Slot::new(board, &card.card_id)
            };
            let now = decks::add_card(conn, &deck.id, &slot, delta)?;
            println!(
                "added {count} {} to {} of {} (now {now})",
                card.label(),
                board.display_name(),
                deck.name
            );
        }
        DeckCommand::Remove {
            deck,
            card,
            count,
            all,
            board,
        } => {
            let deck = find_deck(conn, deck)?;
            remove(conn, &deck, card, (!all).then_some(*count), (*board).into())?;
        }
        DeckCommand::Missing {
            deck,
            market,
            basics,
        } => missing(conn, &find_deck(conn, deck)?, (*market).into(), *basics)?,
        DeckCommand::Tokens { deck } => tokens(conn, &find_deck(conn, deck)?)?,
        DeckCommand::Check { deck, format } => {
            let deck = find_deck(conn, deck)?;
            let Some(format) = format.as_deref().or(deck.format.as_deref()) else {
                bail!("{} has no format; pass --format", deck.name);
            };
            let list = load(conn, &deck)?;
            let issues = check(conn, &list, format)?;
            print_issues(format, &issues);
            if !issues.is_empty() {
                return Ok(ExitCode::from(1));
            }
        }
        DeckCommand::Rename { deck, name } => {
            let deck = find_deck(conn, deck)?;
            let update = DeckUpdate {
                name: Some(name.clone()),
                ..Default::default()
            };
            let renamed = decks::update_deck(conn, &deck.id, &update)?;
            println!("renamed {} to {}", deck.name, renamed.name);
        }
        DeckCommand::Format { deck, format } => {
            let deck = find_deck(conn, deck)?;
            let format = (!format.eq_ignore_ascii_case("none")).then(|| format.clone());
            let update = DeckUpdate {
                format: Some(format),
                ..Default::default()
            };
            let deck = decks::update_deck(conn, &deck.id, &update)?;
            println!("{}", describe(&deck));
        }
        DeckCommand::Delete { deck } => {
            let deck = find_deck(conn, deck)?;
            decks::delete_deck(conn, &deck.id)?;
            println!("deleted {}", describe(&deck));
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// "Mono-Red Aggro [Modern]".
fn describe(deck: &Deck) -> String {
    match &deck.format {
        Some(f) => format!("{} [{}]", deck.name, format_name(f)),
        None => deck.name.clone(),
    }
}

fn format_name(key: &str) -> &str {
    format::display_name(key).unwrap_or(key)
}

/// A deck by id, unambiguous id prefix, or case-insensitive exact name.
fn find_deck(conn: &Connection, query: &str) -> Result<Deck> {
    let all = decks::list_decks(conn)?;
    let q = query.trim();
    if let Some(d) = all.iter().find(|d| d.deck.id.eq_ignore_ascii_case(q)) {
        return Ok(d.deck.clone());
    }
    let lower = q.to_lowercase();
    let matches: Vec<&Deck> = all
        .iter()
        .map(|d| &d.deck)
        .filter(|d| {
            d.name.to_lowercase() == lower
                || (!q.is_empty() && d.id.starts_with(&q.to_ascii_lowercase()))
        })
        .collect();
    match matches.as_slice() {
        [] => bail!("no deck matches `{q}` (see `mooligan deck list`)"),
        [d] => Ok((*d).clone()),
        many => {
            let list: Vec<String> = many
                .iter()
                .map(|d| format!("  {}  {}", d.id, describe(d)))
                .collect();
            bail!("`{q}` matches several decks:\n{}", list.join("\n"))
        }
    }
}

fn load(conn: &Connection, deck: &Deck) -> Result<DeckList> {
    decks::deck(conn, &deck.id)?.with_context(|| format!("deck {} disappeared", deck.id))
}

/// Shortest id prefix length (at least 8) that tells all `ids` apart.
pub fn prefix_len(ids: &[&str]) -> usize {
    let mut sorted = ids.to_vec();
    sorted.sort_unstable();
    let common = sorted
        .windows(2)
        .map(|w| {
            w[0].bytes()
                .zip(w[1].bytes())
                .take_while(|(a, b)| a == b)
                .count()
        })
        .max()
        .unwrap_or(0);
    (common + 1).max(8)
}

fn list(conn: &Connection) -> Result<()> {
    let all = decks::list_decks(conn)?;
    if all.is_empty() {
        eprintln!("no decks (create one with `mooligan deck new` or `mooligan deck import`)");
        return Ok(());
    }
    let ids: Vec<&str> = all.iter().map(|d| d.deck.id.as_str()).collect();
    let n = prefix_len(&ids);
    println!(
        "{:<n$}  {:<32} {:<16} {:>4} {:>4}  {:<6} UPDATED",
        "ID", "NAME", "FORMAT", "MAIN", "SIDE", "COLORS"
    );
    for d in &all {
        println!(
            "{:<n$}  {:<32} {:<16} {:>4} {:>4}  {:<6} {}",
            &d.deck.id[..n.min(d.deck.id.len())],
            d.deck.name,
            d.deck.format.as_deref().map(format_name).unwrap_or("-"),
            d.main_count,
            d.sideboard_count,
            color_letters(d.color_identity),
            date(d.deck.updated_at),
        );
    }
    Ok(())
}

fn show(conn: &Connection, deck: &Deck) -> Result<()> {
    let list = load(conn, deck)?;
    println!("{}", describe(deck));
    println!("id {}", deck.id);
    if !deck.description.is_empty() {
        println!("{}", deck.description);
    }
    let counts: Vec<String> = Board::ALL
        .iter()
        .filter(|&&b| list.count(b) > 0)
        .map(|&b| format!("{} {}", b.display_name(), list.count(b)))
        .collect();
    if counts.is_empty() {
        println!("(empty)");
    } else {
        println!("{}", counts.join(", "));
    }
    for board in Board::ALL {
        let cards: Vec<_> = list.cards.iter().filter(|c| c.board == board).collect();
        if cards.is_empty() {
            continue;
        }
        println!("\n{} ({})", board.display_name(), list.count(board));
        for c in cards {
            match &c.card {
                Some(card) => println!(
                    "{:>4} {:<40} {:<16} {:<5} {}{}",
                    c.quantity,
                    card.name,
                    card.mana_cost.as_deref().unwrap_or(""),
                    card.set_code.to_uppercase(),
                    card.collector_number,
                    match c.finish {
                        Finish::Nonfoil => "",
                        Finish::Foil => " foil",
                        Finish::Etched => " etched",
                    },
                ),
                None => println!("{:>4} {} (not in the catalog)", c.quantity, c.card_id),
            }
        }
    }
    if let Some(format) = &deck.format {
        println!();
        let issues = check(conn, &list, format)?;
        print_issues(format, &issues);
    }
    Ok(())
}

/// The list on stdout, to pipe or paste; the rest on stderr.
fn missing(conn: &Connection, deck: &Deck, market: Marketplace, basics: bool) -> Result<()> {
    let list = load(conn, deck)?;
    let owned = decks::owned_counts(conn, &deck.id)?;
    let mut cards = shopping::missing(conn, &list, &owned, market)?;
    cards.retain(|c| basics || !c.basic_land);
    if cards.is_empty() {
        eprintln!("your collection has every card of {}", deck.name);
        return Ok(());
    }
    print!("{}", shopping::text(&cards));
    let copies: u32 = cards.iter().map(|c| c.quantity).sum();
    let unpriced: u32 = (cards.iter())
        .filter(|c| c.price.is_none())
        .map(|c| c.quantity)
        .sum();
    if unpriced == copies {
        eprintln!("{copies} copies, without a price on {}", market.name());
    } else {
        let total: f64 = (cards.iter())
            .filter_map(|c| Some(c.price? * f64::from(c.quantity)))
            .sum();
        let but = match unpriced {
            0 => String::new(),
            n => format!(", not counting {n} without a price"),
        };
        eprintln!(
            "{copies} copies, about {total:.2} {} on {} in the cheapest printings{but}",
            market.currency().as_str().to_uppercase(),
            market.name()
        );
    }
    match shopping::cart(market, &cards) {
        Cart::Filled(url) => eprintln!("{url}"),
        Cart::Paste(url) => eprintln!("paste the list on {url}"),
    }
    Ok(())
}

fn tokens(conn: &Connection, deck: &Deck) -> Result<()> {
    let Some(tokens) = decks::tokens::tokens(conn, &deck.id)? else {
        bail!("the catalog has no tokens yet; run `mooligan import` again");
    };
    if tokens.is_empty() {
        println!("{} needs no tokens.", deck.name);
    }
    for t in &tokens {
        println!(
            "{:<32} {:<44} own {:<3} {}",
            t.card.name,
            t.card.type_line.as_deref().unwrap_or(""),
            t.owned,
            t.sources.join(", "),
        );
    }
    Ok(())
}

fn check(conn: &Connection, list: &DeckList, format: &str) -> Result<Vec<Issue>> {
    let entries: Vec<legality::Entry> = list
        .cards
        .iter()
        .map(|c| legality::Entry {
            board: c.board,
            card_id: c.card_id.clone(),
            oracle_id: c.oracle_id.clone(),
            quantity: c.quantity,
        })
        .collect();
    Ok(legality::check(conn, format, &entries)?)
}

fn print_issues(format: &str, issues: &[Issue]) {
    let name = format_name(format);
    if issues.is_empty() {
        println!("Legal in {name}.");
    } else {
        println!("Not legal in {name}:");
        for i in issues {
            println!("  - {}", i.message);
        }
    }
}

/// Remove `count` copies (`None`: all) of a card from `board`: the named
/// printing when one was given, else any printing of the card.
fn remove(
    conn: &Connection,
    deck: &Deck,
    input: &str,
    count: Option<u32>,
    board: Board,
) -> Result<()> {
    let list = load(conn, deck)?;
    let id = input.trim().to_ascii_lowercase();
    // A printing id that left the catalog can still be removed.
    let (label, target) = if let Some(c) = list.cards.iter().find(|c| c.card_id == id) {
        let name = c
            .card
            .as_ref()
            .map_or_else(|| id.clone(), |c| c.name.clone());
        (name, Target::Printing(id))
    } else {
        let card = resolve_card(conn, input)?;
        if card.exact_printing {
            (card.label(), Target::Printing(card.card_id))
        } else {
            (card.name, Target::Card(card.oracle_id))
        }
    };
    let matches = |c: &&DeckCard| target.matches(c);
    let slots: Vec<_> = list
        .cards
        .iter()
        .filter(|c| c.board == board)
        .filter(matches)
        .collect();
    if slots.is_empty() {
        let elsewhere: Vec<&str> = Board::ALL
            .iter()
            .filter(|&&b| list.cards.iter().filter(matches).any(|c| c.board == b))
            .map(|b| b.as_str())
            .collect();
        if elsewhere.is_empty() {
            bail!("{label} isn't in {}", deck.name);
        }
        bail!(
            "{label} isn't in the {} of {} (it's in: {}; use --board)",
            board.display_name().to_lowercase(),
            deck.name,
            elsewhere.join(", ")
        );
    }
    let present: u32 = slots.iter().map(|c| c.quantity).sum();
    let wanted = count.unwrap_or(present);
    if wanted > present {
        eprintln!("warning: only {present} {label} in the deck");
    }
    let mut left = wanted.min(present);
    let removed = left;
    for slot in slots {
        if left == 0 {
            break;
        }
        let take = left.min(slot.quantity);
        decks::add_card(conn, &deck.id, &slot.slot(), -i32::try_from(take)?)?;
        left -= take;
    }
    println!(
        "removed {removed} {label} from {} of {} ({} left)",
        board.display_name(),
        deck.name,
        present - removed
    );
    Ok(())
}

/// Which slots `deck remove` takes copies from.
enum Target {
    /// One printing (by id).
    Printing(String),
    /// Any printing of an Oracle card.
    Card(String),
}

impl Target {
    fn matches(&self, c: &DeckCard) -> bool {
        match self {
            Target::Printing(id) => c.card_id == *id,
            Target::Card(oracle) => c.oracle_id == *oracle,
        }
    }
}

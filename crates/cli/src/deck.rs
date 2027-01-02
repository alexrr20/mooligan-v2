//! `scrollrack deck …`

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Subcommand, ValueEnum};
use rusqlite::Connection;
use scrollrack_core::bracket::{self, Bracket};
use scrollrack_core::buildable::{self, Archidekt, Match, Pool, Search, Store};
use scrollrack_core::category;
use scrollrack_core::combos::{self, Combo, Lack};
use scrollrack_core::deck_sites::Having;
use scrollrack_core::decklist::{self, Style};
use scrollrack_core::decks::shopping::{self, Cart};
use scrollrack_core::decks::{self, Deck, DeckCard, DeckList, DeckUpdate, Slot, categories};
use scrollrack_core::friends;
use scrollrack_core::legality::{self, Issue};
use scrollrack_core::model::{Board, Finish, Marketplace, format};
use scrollrack_core::sync::{Error, TokenStore, account};

use crate::account::{connect, explain, sync, time};
use crate::common::{
    color_letters, date, parse_count, print_report, read_list, resolve_card, write_output,
};
use crate::group::find_group;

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
    /// Write a deck as an Arena or MTGO deck list, as one for Archidekt or
    /// Moxfield, or as a CSV. The last three have the cards' categories.
    Export {
        /// Deck id, unambiguous id prefix, or name.
        deck: String,
        #[arg(long, value_enum, default_value_t = StyleArg::Arena)]
        style: StyleArg,
        /// Mark foil (`*F*`) and etched (`*E*`) cards, for deck sites. MTG
        /// Arena doesn't take these. Not in MTGO lists; always in the others.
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
    /// Say what a card is in a deck for, in your own words: put it in these
    /// categories, besides those it has.
    Categorize {
        /// Deck id, unambiguous id prefix, or name.
        deck: String,
        /// A card of the deck: its name, or the id of any printing.
        card: String,
        /// Such as Ramp or "Card draw".
        #[arg(required_unless_present = "only")]
        categories: Vec<String>,
        /// Take the card out of any other category. Without categories, out of
        /// all of them.
        #[arg(long)]
        only: bool,
        /// Take the card out of these instead.
        #[arg(long, conflicts_with = "only")]
        remove: bool,
    },
    /// List the categories of a deck's cards, or change one on every card that
    /// has it.
    Categories {
        /// Deck id, unambiguous id prefix, or name.
        deck: String,
        /// Give a category another name. With the name of another one, they
        /// become one.
        #[arg(long, num_args = 2, value_names = ["CATEGORY", "NAME"], conflicts_with = "delete")]
        rename: Option<Vec<String>>,
        /// Delete a category. Its cards stay in the deck.
        #[arg(long, value_name = "CATEGORY")]
        delete: Option<String>,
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
    /// Change every card to its cheapest printing, foil or not.
    Cheapest {
        /// Deck id, unambiguous id prefix, or name.
        deck: String,
        /// Whose prices.
        #[arg(long, value_enum, default_value_t = MarketArg::Tcgplayer)]
        market: MarketArg,
    },
    /// Find Commander decks you own most of the cards of.
    ///
    /// Looks on Archidekt for popular decks with some of your cards, and
    /// compares the most promising ones, and those found before, with your
    /// collection. Each time goes by other cards, and once your collection has
    /// changed a lot, it starts over. `deck import` takes the links.
    Find {
        /// Build from this group of your cards (id, unambiguous id prefix, or
        /// name), rather than the whole collection.
        #[arg(long)]
        group: Option<String>,
        /// Only decks led by this card.
        #[arg(long)]
        commander: Option<String>,
        /// Only decks you have at least this percentage of.
        #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u32).range(0..=100))]
        min: u32,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Whose prices.
        #[arg(long, value_enum, default_value_t = MarketArg::Tcgplayer)]
        market: MarketArg,
        /// Don't look for more: only compare the decks found before.
        #[arg(long)]
        offline: bool,
    },
    /// List the tokens, emblems and other extras a deck's cards make or use.
    Tokens {
        /// Deck id, unambiguous id prefix, or name.
        deck: String,
    },
    /// List the combos in a deck, and the cards that would add more. Get them
    /// with `scrollrack combos` first.
    Combos {
        /// Deck id, unambiguous id prefix, or name.
        deck: String,
        /// How to do them, too.
        #[arg(long)]
        steps: bool,
        /// Show this many cards that would add combos.
        #[arg(long, default_value_t = 10)]
        near: usize,
    },
    /// Estimate a Commander deck's bracket, or say which it is. Takes two-card
    /// combos into account once `scrollrack combos` got them.
    Bracket {
        /// Deck id, unambiguous id prefix, or name.
        deck: String,
        /// The bracket to give the deck, 1 to 5, or `none` to go by the
        /// estimate again.
        bracket: Option<String>,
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
    /// Let everyone with an account see a deck, like it and comment on it.
    Publish {
        /// Deck id, unambiguous id prefix, or name.
        deck: String,
    },
    /// Make a public deck private again. Its views, likes and comments are
    /// kept, for if it's published again.
    Unpublish {
        /// Deck id, unambiguous id prefix, or name.
        deck: String,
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
    Archidekt,
    Moxfield,
    Csv,
}

impl From<StyleArg> for Style {
    fn from(s: StyleArg) -> Style {
        match s {
            StyleArg::Arena => Style::Arena,
            StyleArg::Mtgo => Style::Mtgo,
            StyleArg::Archidekt => Style::Archidekt,
            StyleArg::Moxfield => Style::Moxfield,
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

/// `store`: the file for decks from Archidekt.
/// Where the databases with what other sites know are.
pub struct Stores {
    pub archidekt: PathBuf,
    pub combos: PathBuf,
}

pub fn run(
    conn: &Connection,
    stores: &Stores,
    tokens: &TokenStore,
    cmd: &DeckCommand,
) -> Result<ExitCode> {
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
        DeckCommand::Categorize {
            deck,
            card,
            categories,
            only,
            remove,
        } => {
            let list = load(conn, &find_deck(conn, deck)?)?;
            let edit = match (only, remove) {
                (true, _) => categories::set,
                (_, true) => categories::remove,
                _ => categories::add,
            };
            categorize(conn, &list, card, categories, edit)?;
        }
        DeckCommand::Categories {
            deck,
            rename,
            delete,
        } => {
            let list = load(conn, &find_deck(conn, deck)?)?;
            edit_categories(conn, &list, rename.as_deref(), delete.as_deref())?;
        }
        DeckCommand::Missing {
            deck,
            market,
            basics,
        } => missing(conn, &find_deck(conn, deck)?, (*market).into(), *basics)?,
        DeckCommand::Cheapest { deck, market } => {
            let deck = find_deck(conn, deck)?;
            match decks::use_cheapest_printings(conn, &deck.id, (*market).into())? {
                0 => println!("no printings changed in {}", deck.name),
                n => println!("changed the printing of {n} copies in {}", deck.name),
            }
        }
        DeckCommand::Find {
            group,
            commander,
            min,
            limit,
            market,
            offline,
        } => {
            let group = (group.as_deref())
                .map(|g| find_group(conn, g))
                .transpose()?;
            let pool = Pool::load(conn, group.as_ref().map(|g| g.id.as_str()))?;
            let commander = (commander.as_deref())
                .map(|c| resolve_card(conn, c))
                .transpose()?
                .map(|c| c.name);
            if !offline {
                find_more(conn, &stores.archidekt, pool.clone(), commander.as_deref())?;
            }
            let decks = Store::open(&stores.archidekt)?;
            let mut found = buildable::matches(conn, &decks, &pool, (*market).into())?;
            if found.outdated {
                eprintln!(
                    "your cards have changed a lot since the last search, and what it found was \
                     for others; search again"
                );
                return Ok(ExitCode::SUCCESS);
            }
            found.decks.retain(|d| {
                let led = |c: &String| d.commanders.contains(c);
                d.percent() >= *min && commander.as_ref().is_none_or(led)
            });
            list_found(&found.decks, *limit, (*market).into());
        }
        DeckCommand::Tokens { deck } => list_tokens(conn, &find_deck(conn, deck)?)?,
        DeckCommand::Combos { deck, steps, near } => {
            let list = load(conn, &find_deck(conn, deck)?)?;
            list_combos(conn, &stores.combos, &list, *steps, *near)?;
        }
        DeckCommand::Bracket { deck, bracket } => {
            let list = load(conn, &find_deck(conn, deck)?)?;
            let pick = bracket.as_deref().map(parse_bracket).transpose()?;
            print_bracket(conn, &stores.combos, list, pick)?;
        }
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
        DeckCommand::Publish { deck } => {
            signed_in(conn)?;
            let deck = find_deck(conn, deck)?;
            // The server shows nobody a deck by someone without a name.
            let profile = connect(conn, tokens)?.social()?.profile;
            if profile.username.is_none() {
                bail!(
                    "pick a username first, to publish decks under: `scrollrack friends username NAME`"
                );
            }
            set_public(conn, tokens, &deck, true)?;
            println!(
                "everyone with an account can see {} now, primer included",
                describe(&deck)
            );
        }
        DeckCommand::Unpublish { deck } => {
            signed_in(conn)?;
            let deck = find_deck(conn, deck)?;
            set_public(conn, tokens, &deck, false)?;
            println!("only you can see {} now", describe(&deck));
        }
        DeckCommand::Delete { deck } => {
            let deck = find_deck(conn, deck)?;
            decks::delete_deck(conn, &deck.id)?;
            println!("deleted {}", describe(&deck));
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Whether a deck is public only means something with an account.
fn signed_in(conn: &Connection) -> Result<()> {
    match account::current(conn)? {
        Some(_) => Ok(()),
        None => Err(explain(Error::SignedOut)),
    }
}

/// Make a deck public or private, and tell the server right away.
fn set_public(conn: &Connection, tokens: &TokenStore, deck: &Deck, public: bool) -> Result<()> {
    let update = DeckUpdate {
        public: Some(public),
        ..Default::default()
    };
    decks::update_deck(conn, &deck.id, &update)?;
    sync(conn, tokens).with_context(|| {
        let now = if public { "private" } else { "public" };
        format!(
            "the server hasn't heard yet, so {} is still {now} there; `scrollrack sync` tries again",
            deck.name
        )
    })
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
        [] => bail!("no deck matches `{q}` (see `scrollrack deck list`)"),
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
        eprintln!("no decks (create one with `scrollrack deck new` or `scrollrack deck import`)");
        return Ok(());
    }
    let ids: Vec<&str> = all.iter().map(|d| d.deck.id.as_str()).collect();
    let n = prefix_len(&ids);
    let signed_in = account::current(conn)?.is_some();
    println!(
        "{:<n$}  {:<32} {:<16} {:>4} {:>4}  {:<6} UPDATED",
        "ID", "NAME", "FORMAT", "MAIN", "SIDE", "COLORS"
    );
    for d in &all {
        println!(
            "{:<n$}  {:<32} {:<16} {:>4} {:>4}  {:<6} {}{}",
            &d.deck.id[..n.min(d.deck.id.len())],
            d.deck.name,
            d.deck.format.as_deref().map(format_name).unwrap_or("-"),
            d.main_count,
            d.sideboard_count,
            color_letters(d.color_identity),
            date(d.deck.updated_at),
            if signed_in && d.deck.public {
                "  public"
            } else {
                ""
            },
        );
    }
    Ok(())
}

/// Who can see a deck, and what they made of it. `None` while signed out.
fn visibility(conn: &Connection, deck: &Deck) -> Result<Option<String>> {
    if account::current(conn)?.is_none() {
        return Ok(None);
    }
    if !deck.public {
        return Ok(Some("private".into()));
    }
    let snapshot = friends::snapshot(conn)?;
    let stats = (snapshot.as_ref()).and_then(|s| Some((s.decks.get(&deck.id)?, s.refreshed_at)));
    let Some((stats, at)) = stats else {
        return Ok(Some("public".into()));
    };
    let some = |n: u64, what: &str| match n {
        1 => format!("1 {what}"),
        n => format!("{n} {what}s"),
    };
    Ok(Some(format!(
        "public: {}, {}, {} (as of {})",
        some(stats.views, "view"),
        some(stats.likes, "like"),
        some(stats.comments, "comment"),
        time(at)
    )))
}

fn show(conn: &Connection, deck: &Deck) -> Result<()> {
    let list = load(conn, deck)?;
    println!("{}", describe(deck));
    println!("id {}", deck.id);
    if let Some(visibility) = visibility(conn, deck)? {
        println!("{visibility}");
    }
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
                    "{:>4} {:<40} {:<16} {:<5} {}{}{}",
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
                    match c.categories.join(", ") {
                        none if none.is_empty() => none,
                        names => format!("  [{names}]"),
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

/// Look for decks on Archidekt, saying how it goes on stderr.
fn find_more(conn: &Connection, store: &Path, pool: Pool, commander: Option<&str>) -> Result<()> {
    let decks = Store::open(store)?;
    let mut search = match commander {
        Some(commander) => Search::led_by(Archidekt, decks, conn, pool, commander)?,
        None => {
            if pool.is_empty() {
                bail!("there are no cards to build with; see `scrollrack collection import`");
            }
            Search::new(Archidekt, decks, conn, pool)?
        }
    };
    let mut nth = 0;
    loop {
        match search.step(conn) {
            Ok(more) => {
                let at = search.progress();
                if at.nth > nth {
                    nth = at.nth;
                    match &at.having {
                        Some(Having::Commander(name)) => eprintln!("decks led by {name}…"),
                        Some(Having::Card(name)) => {
                            eprintln!("decks with {name} ({nth} of {})…", at.all);
                        }
                        None => {}
                    }
                    if nth == at.all && at.to_read > 0 {
                        eprintln!("{} decks to read…", at.to_read);
                    }
                }
                if !more {
                    break;
                }
            }
            // There may be enough from before.
            Err(buildable::Error::Db(e)) => return Err(e.into()),
            Err(e) => {
                eprintln!("{e}");
                break;
            }
        }
    }
    eprintln!("{} more decks found", search.progress().found);
    Ok(())
}

fn list_found(decks: &[Match], limit: usize, market: Marketplace) {
    if decks.is_empty() {
        eprintln!("none of the decks found so far match");
        return;
    }
    let currency = market.currency().as_str().to_uppercase();
    let some = |n: i64, what: &str| match n {
        1 => format!("1 {what}"),
        n => format!("{n} {what}s"),
    };
    for d in decks.iter().take(limit) {
        let but = match d.unpriced {
            0 => String::new(),
            n => format!(", not counting {n} without a price"),
        };
        let rest = match d.to_buy() {
            0 => "nothing to buy".into(),
            n if n == d.unpriced => format!("{n} to buy"),
            n => format!("{n} to buy, about {:.2} {currency}{but}", d.cost),
        };
        let elsewhere = match d.elsewhere {
            0 => String::new(),
            n => format!(", {n} elsewhere in your collection"),
        };
        println!(
            "{:>3}%  {} — {}, by {}\n      {} of {} cards; {rest}{elsewhere}\n      \
             {}, {}, {}\n      {}",
            d.percent(),
            d.name.split_whitespace().collect::<Vec<_>>().join(" "),
            d.led_by(),
            d.owner,
            d.have,
            d.needed,
            some(d.views, "view"),
            some(d.likes, "like"),
            some(d.comments, "comment"),
            d.url()
        );
    }
    eprintln!("basic lands aren't counted");
}

fn list_tokens(conn: &Connection, deck: &Deck) -> Result<()> {
    let Some(tokens) = decks::tokens::tokens(conn, &deck.id)? else {
        bail!("the catalog has no tokens yet; run `scrollrack import` again");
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

fn list_combos(
    conn: &Connection,
    store: &Path,
    list: &DeckList,
    steps: bool,
    near: usize,
) -> Result<()> {
    let store = combos::Store::open(store)?;
    let Some(info) = store.info()? else {
        bail!("there are no combos yet; run `scrollrack combos` to get them");
    };
    let found = combos::find(conn, &store, list)?;
    match found.included.len() {
        0 => println!("No combos in {}.", list.deck.name),
        1 => println!("1 combo in {}:", list.deck.name),
        n => println!("{n} combos in {}:", list.deck.name),
    }
    for combo in &found.included {
        println!("\n{}\n  {}", with(combo), combo.results.join(", "));
        if !combo.check.is_empty() {
            println!("  check that you have: {}", combo.check.join(", "));
        }
        if steps {
            if !combo.mana.is_empty() {
                println!("  mana: {}", combo.mana);
            }
            for line in &combo.prerequisites {
                println!("  - {line}");
            }
            for (i, line) in combo.steps.iter().enumerate() {
                println!("  {}. {line}", i + 1);
            }
        }
        println!("  {}", combo.url());
    }
    if near > 0 && !found.near.is_empty() {
        println!("\nOne card away:");
    }
    for near in found.near.iter().take(near) {
        let owned = match near.lack {
            Lack::Card { owned: 1.., .. } => ", in your collection",
            _ => "",
        };
        let combos = if near.total == 1 { "combo" } else { "combos" };
        println!("\n{} ({} {combos}{owned})", near.lack.name(), near.total);
        for combo in &near.combos {
            println!("  with {}: {}", with(combo), combo.results.join(", "));
            if !combo.check.is_empty() {
                println!("    check that you have: {}", combo.check.join(", "));
            }
        }
    }
    eprintln!(
        "from Commander Spellbook, {}, as of {}",
        combos::SITE_URL,
        info.made.as_deref().unwrap_or("an unknown date")
    );
    Ok(())
}

/// What a combo is made of, but for what the deck lacks.
fn with(combo: &Combo) -> String {
    let cards = combo.cards.iter().map(|c| c.name.clone());
    let kinds = combo.kinds.iter().map(|kind| format!("[{kind}]"));
    cards.chain(kinds).collect::<Vec<_>>().join(" + ")
}

/// `None` for "none".
fn parse_bracket(bracket: &str) -> Result<Option<Bracket>> {
    if bracket.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    let known = bracket.parse().ok().and_then(Bracket::from_number);
    match known {
        Some(bracket) => Ok(Some(bracket)),
        None => bail!("{bracket:?} isn't a bracket: use 1 to 5, or none"),
    }
}

/// Give the deck the bracket `pick` first, if there's one. Only decks that
/// brackets are for can get one, but any can lose it.
fn print_bracket(
    conn: &Connection,
    store: &Path,
    mut list: DeckList,
    pick: Option<Option<Bracket>>,
) -> Result<()> {
    let update = DeckUpdate {
        bracket: pick,
        ..Default::default()
    };
    let clear = pick == Some(None);
    if clear {
        list.deck = decks::update_deck(conn, &list.deck.id, &update)?;
    }
    let estimate = combos::Store::open(store)
        .map_err(anyhow::Error::from)
        .and_then(|store| Ok(bracket::estimate(conn, Some(&store), &list)?));
    let estimate = match estimate {
        // What was asked for is done.
        Err(e) if clear => {
            eprintln!("warning: can't estimate the bracket: {e:#}");
            None
        }
        estimate => estimate?,
    };
    let Some(estimate) = estimate else {
        if clear {
            println!("{} has no bracket", list.deck.name);
            return Ok(());
        }
        bail!("{} isn't a Commander deck, or has no cards", list.deck.name);
    };
    if pick.is_some() && !clear {
        list.deck = decks::update_deck(conn, &list.deck.id, &update)?;
    }
    let called = |b: Bracket| format!("{}, {}", b.number(), b.name());
    let picked = list.deck.bracket;
    let bracket = picked.unwrap_or(estimate.bracket);
    println!("Bracket {}", called(bracket));
    println!("{}", bracket.pace());
    if picked.is_some() {
        println!("picked; by its cards it's {}", called(estimate.bracket));
    }
    for found in &estimate.found {
        let least = match found.least {
            Bracket::Battlecruiser => "any bracket".to_string(),
            Bracket::Unlimited => "bracket 5".to_string(),
            least => format!("bracket {} or higher", least.number()),
        };
        println!("\n{}: {least}", found.title());
        for what in &found.what {
            println!("  {what}");
        }
    }
    let over = estimate.too_much_for(bracket);
    if !over.is_empty() {
        eprintln!(
            "\nthe cards don't match bracket {}: {}",
            bracket.number(),
            over.join(", ")
        );
    }
    if !estimate.combos_known {
        eprintln!("\ntwo-card combos aren't counted; run `scrollrack combos` to get them");
    }
    eprintln!(
        "\nan estimate of the lowest bracket for these cards, by the rules of {}; how the deck \
         is meant to play can put it higher\n{}",
        bracket::SINCE,
        bracket::URL
    );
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

/// What a change to a card's categories makes of them: [`categories::add`] and
/// the like.
type Edit = fn(&Connection, &str, &str, &[String]) -> Result<Vec<String>, decks::Error>;

/// Change the categories of a card of the deck, in every printing of it.
fn categorize(
    conn: &Connection,
    list: &DeckList,
    input: &str,
    names: &[String],
    edit: Edit,
) -> Result<()> {
    let id = input.trim().to_ascii_lowercase();
    let oracle_id = match list.cards.iter().find(|c| c.card_id == id) {
        // Also of a printing that left the catalog.
        Some(card) => card.oracle_id.clone(),
        None => resolve_card(conn, input)?.oracle_id,
    };
    let Some(card) = list.cards.iter().find(|c| c.oracle_id == oracle_id) else {
        bail!("{input} isn't in {}", list.deck.name);
    };
    let name = (card.card.as_ref()).map_or(card.card_id.as_str(), |c| &c.name);
    let now = edit(conn, &list.deck.id, &oracle_id, names)?;
    match now.as_slice() {
        [] => println!("{name} has no categories in {}", list.deck.name),
        now => println!("{name} in {}: {}", list.deck.name, now.join(", ")),
    }
    Ok(())
}

/// Rename (from and to) or delete a category of the deck, or list them all with
/// how many cards are in each.
fn edit_categories(
    conn: &Connection,
    list: &DeckList,
    rename: Option<&[String]>,
    delete: Option<&str>,
) -> Result<()> {
    let deck = &list.deck;
    let all = categories::of_deck(&list.cards);
    let known = |name: &str| match all.iter().find(|c| category::key(c) == category::key(name)) {
        Some(known) => Ok(known),
        None => bail!("{} has no category `{name}`", deck.name),
    };
    if let Some([from, to]) = rename {
        let from = known(from)?;
        categories::rename(conn, &deck.id, from, to)?;
        println!("renamed {from} to {to} in {}", deck.name);
    } else if let Some(name) = delete {
        let name = known(name)?;
        categories::delete(conn, &deck.id, name)?;
        println!("deleted {name} from {}", deck.name);
    } else if all.is_empty() {
        eprintln!("no categories (give a card some with `scrollrack deck categorize`)");
    } else {
        for name in &all {
            let has = |c: &&DeckCard| {
                (c.categories.iter()).any(|has| category::key(has) == category::key(name))
            };
            let copies: u32 = list.cards.iter().filter(has).map(|c| c.quantity).sum();
            println!("{copies:>4} {name}");
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_deck_can_lose_its_bracket() {
        let conn = scrollrack_core::db::open_user_in_memory().unwrap();
        let id = (decks::create_deck(&conn, "Burn", Some("modern")).unwrap()).id;
        let list = || decks::deck(&conn, &id).unwrap().unwrap();
        let update = DeckUpdate {
            bracket: Some(Some(Bracket::Clash)),
            ..Default::default()
        };
        decks::update_deck(&conn, &id, &update).unwrap();

        let give = |pick| print_bracket(&conn, ":memory:".as_ref(), list(), pick);
        assert!(give(None).is_err());
        assert!(give(Some(Some(Bracket::HighPower))).is_err());
        assert_eq!(list().deck.bracket, Some(Bracket::Clash));
        give(Some(None)).unwrap();
        assert_eq!(list().deck.bracket, None);

        // Even if the combos can't be read, here as it's a directory.
        decks::update_deck(&conn, &id, &update).unwrap();
        let broken = std::env::temp_dir();
        assert!(print_bracket(&conn, &broken, list(), None).is_err());
        print_bracket(&conn, &broken, list(), Some(None)).unwrap();
        assert_eq!(list().deck.bracket, None);
    }
}

//! `mooligan collection …`

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use mooligan_core::collection::{self, CollectionEntry, ImportMode, ListOptions, Slot, Sort};
use mooligan_core::decklist::Style;
use mooligan_core::model::{Condition, Finish};
use rusqlite::Connection;

use crate::common::{
    CardRef, parse_count, print_report, read_input, resolve_card, usd, write_output,
};

#[derive(Subcommand)]
pub enum CollectionCommand {
    /// List owned cards, optionally filtered by a search query
    /// (`mooligan collection list 't:creature c:g'`).
    List {
        #[arg(allow_hyphen_values = true)]
        query: Option<String>,
        #[arg(long, value_enum, default_value_t = SortArg::Name)]
        sort: SortArg,
        #[arg(long, default_value_t = 200)]
        limit: usize,
    },
    /// Add copies: a Scryfall printing id or a name, optionally
    /// `"Name (SET) 123"` (a `*F*` / `*E*` marker sets the finish).
    Add {
        /// Scryfall printing id, card name, or "Name (SET) 123".
        card: String,
        #[arg(short = 'n', long = "count", default_value_t = 1, value_parser = parse_count)]
        count: u32,
        #[command(flatten)]
        slot: SlotArgs,
    },
    /// Remove copies. Without a printing, finish or condition, takes from
    /// any matching entry (newest printing first).
    Remove {
        /// Scryfall printing id, card name, or "Name (SET) 123".
        card: String,
        #[arg(short = 'n', long = "count", default_value_t = 1, value_parser = parse_count,
              conflicts_with = "all")]
        count: u32,
        /// Remove every matching copy.
        #[arg(long)]
        all: bool,
        #[command(flatten)]
        slot: SlotArgs,
    },
    /// Add a card list (Arena/MTGO/plain `4 Name` lines; `-` reads stdin).
    Import {
        /// Card list file, or `-` for stdin.
        file: String,
        /// Replace the whole collection with the list instead of adding.
        #[arg(long)]
        replace: bool,
    },
    /// Write the collection as a card list.
    Export {
        #[arg(long, value_enum, default_value_t = crate::deck::StyleArg::Arena)]
        style: crate::deck::StyleArg,
        /// Output file (default: stdout).
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Totals and value.
    Stats,
}

#[derive(Args, Default)]
pub struct SlotArgs {
    #[arg(long, group = "finish")]
    foil: bool,
    #[arg(long, group = "finish")]
    etched: bool,
    /// Just nonfoil copies, where any would do.
    #[arg(long, group = "finish")]
    nonfoil: bool,
    /// Card condition (default when adding a new card: nm).
    #[arg(long, value_enum)]
    condition: Option<ConditionArg>,
}

impl SlotArgs {
    pub fn finish(&self) -> Option<Finish> {
        if self.foil {
            Some(Finish::Foil)
        } else if self.etched {
            Some(Finish::Etched)
        } else if self.nonfoil {
            Some(Finish::Nonfoil)
        } else {
            None
        }
    }

    pub fn condition(&self) -> Option<Condition> {
        self.condition.map(|c| match c {
            ConditionArg::Nm => Condition::NearMint,
            ConditionArg::Lp => Condition::LightlyPlayed,
            ConditionArg::Mp => Condition::ModeratelyPlayed,
            ConditionArg::Hp => Condition::HeavilyPlayed,
            ConditionArg::Dmg => Condition::Damaged,
        })
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub enum ConditionArg {
    Nm,
    Lp,
    Mp,
    Hp,
    Dmg,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum SortArg {
    Name,
    Updated,
    Value,
    Set,
}

pub fn run(conn: &Connection, cmd: &CollectionCommand) -> Result<()> {
    match cmd {
        CollectionCommand::List { query, sort, limit } => {
            let page = collection::list(conn, &list_options(query.as_deref(), *sort, *limit))?;
            for e in &page.entries {
                print_entry(e);
            }
            eprintln!("{} of {} entries", page.entries.len(), page.total);
        }
        CollectionCommand::Add { card, count, slot } => {
            let card = resolve_card(conn, card)?;
            if slot.nonfoil && card.finish.is_some() {
                bail!("--nonfoil contradicts the card's finish marker");
            }
            let s = Slot {
                card_id: card.card_id.clone(),
                finish: slot.finish().or(card.finish).unwrap_or_default(),
                condition: slot.condition().unwrap_or_default(),
                lang: None,
            };
            let now = collection::add(conn, &s, i32::try_from(*count)?)?;
            println!(
                "added {count} {} {} {} (now {now})",
                card.label(),
                s.finish.as_str(),
                s.condition.label()
            );
        }
        CollectionCommand::Remove {
            card,
            count,
            all,
            slot,
        } => remove(conn, card, (!all).then_some(*count), slot)?,
        CollectionCommand::Import { file, replace } => {
            let text = read_input(file)?;
            let mode = if *replace {
                ImportMode::Replace
            } else {
                ImportMode::Add
            };
            let report = collection::import_text(conn, &text, mode)
                .with_context(|| format!("importing {file}"))?;
            print_report(&report);
        }
        CollectionCommand::Export { style, output } => {
            let style = match style {
                crate::deck::StyleArg::Arena => Style::Arena,
                crate::deck::StyleArg::Mtgo => Style::Mtgo,
            };
            let exported = collection::export_text(conn, style)?;
            for id in &exported.missing {
                eprintln!("warning: card {id} is no longer in the catalog; left out");
            }
            write_output(output.as_deref(), &exported.text)?;
        }
        CollectionCommand::Stats => {
            let s = collection::stats(conn)?;
            println!("{:<10} {:>10}", "cards", s.cards);
            println!("{:<10} {:>10}", "printings", s.printings);
            println!("{:<10} {:>10}", "copies", s.copies);
            println!("{:<10} {:>10}", "value USD", format!("${:.2}", s.value_usd));
            println!("{:<10} {:>10}", "value EUR", format!("€{:.2}", s.value_eur));
        }
    }
    Ok(())
}

/// What `list` asks for.
pub fn list_options(query: Option<&str>, sort: SortArg, limit: usize) -> ListOptions {
    ListOptions {
        query: query.unwrap_or_default().to_string(),
        sort: match sort {
            SortArg::Name => Sort::Name,
            SortArg::Updated => Sort::Updated,
            SortArg::Value => Sort::Value,
            SortArg::Set => Sort::Set,
        },
        limit,
        offset: 0,
    }
}

pub fn print_entry(e: &CollectionEntry) {
    let (name, set, number) = match &e.card {
        Some(c) => (
            c.name.as_str(),
            c.set_code.to_uppercase(),
            c.collector_number.as_str(),
        ),
        None => (e.card_id.as_str(), String::new(), ""),
    };
    println!(
        "{:>4} {:<40} {:<5} {:<6} {:<7} {:<3} {:<3} {:>9}",
        e.quantity,
        name,
        set,
        number,
        e.finish.as_str(),
        e.condition.label(),
        e.lang,
        usd(e.unit_usd()),
    );
}

/// Those of a card's `entries` that match the printing (if named), finish
/// and condition.
pub fn matching(
    entries: Vec<CollectionEntry>,
    card: &CardRef,
    slot: &SlotArgs,
) -> Vec<CollectionEntry> {
    let finish = slot.finish().or(card.finish);
    let condition = slot.condition();
    entries
        .into_iter()
        .filter(|e| !card.exact_printing || e.card_id == card.card_id)
        .filter(|e| finish.is_none_or(|f| e.finish == f))
        .filter(|e| condition.is_none_or(|c| e.condition == c))
        .collect()
}

/// Remove `count` copies (`None`: all) of a card from the entries matching
/// the printing (if named), finish and condition.
fn remove(conn: &Connection, input: &str, count: Option<u32>, slot: &SlotArgs) -> Result<()> {
    let card = resolve_card(conn, input)?;
    let entries = collection::entries_for_card(conn, &card.oracle_id)?;
    let entries = matching(entries, &card, slot);
    let label = if card.exact_printing {
        card.label()
    } else {
        card.name.clone()
    };
    if entries.is_empty() {
        bail!("no matching {label} in the collection");
    }
    let present: u32 = entries.iter().map(|e| e.quantity).sum();
    let wanted = count.unwrap_or(present);
    if wanted > present {
        eprintln!("warning: only {present} matching {label} in the collection");
    }
    let mut left = wanted.min(present);
    let removed = left;
    for e in &entries {
        if left == 0 {
            break;
        }
        let take = left.min(e.quantity);
        let s = Slot {
            card_id: e.card_id.clone(),
            finish: e.finish,
            condition: e.condition,
            lang: Some(e.lang.clone()),
        };
        collection::add(conn, &s, -i32::try_from(take)?)?;
        left -= take;
    }
    println!(
        "removed {removed} {label} ({} matching left)",
        present - removed
    );
    Ok(())
}

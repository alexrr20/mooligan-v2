//! `mooligan group …`

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use mooligan_core::collection::{self, CollectionEntry, ListOptions, Slot};
use mooligan_core::decklist::Style;
use mooligan_core::groups::{self, Group, GroupSummary, ImportFrom, Kind};
use rusqlite::Connection;

use crate::collection::{SlotArgs, SortArg, list_options, matching, print_entry};
use crate::common::{
    CardRef, is_scryfall_id, parse_count, print_report, read_input, resolve_card, write_output,
};
use crate::deck::{StyleArg, prefix_len};

#[derive(Subcommand)]
pub enum GroupCommand {
    /// List groups.
    List,
    /// Create an empty group.
    New {
        name: String,
        /// For cards you want, such as a wishlist, instead of cards from
        /// your collection.
        #[arg(long)]
        wanted: bool,
    },
    /// Show a group's cards, optionally filtered by a search query.
    Show {
        /// Group id, unambiguous id prefix, or name.
        group: String,
        #[arg(allow_hyphen_values = true)]
        query: Option<String>,
        #[arg(long, value_enum, default_value_t = SortArg::Name)]
        sort: SortArg,
        #[arg(long, default_value_t = 200)]
        limit: usize,
    },
    /// Put copies in a group. From your collection, that's any printing,
    /// finish and condition you don't rule out (newest printing first).
    Add {
        /// Group id, unambiguous id prefix, or name.
        group: String,
        /// Scryfall printing id, card name, or "Name (SET) 123".
        card: String,
        #[arg(short = 'n', long = "count", default_value_t = 1, value_parser = parse_count)]
        count: u32,
        #[command(flatten)]
        slot: SlotArgs,
    },
    /// Put every card that matches a search query in a group (all of them
    /// without one): whole piles, or one copy of each if it's for cards you
    /// want.
    AddAll {
        /// Group id, unambiguous id prefix, or name.
        group: String,
        #[arg(allow_hyphen_values = true)]
        query: Option<String>,
        /// Take them from this group instead of the whole collection.
        #[arg(long)]
        from: Option<String>,
    },
    /// Put a card list in a group (Arena/MTGO/plain `4 Name` lines; `-` reads
    /// stdin). From your collection, that's the copies you have.
    Import {
        /// Group id, unambiguous id prefix, or name.
        group: String,
        /// Card list file, or `-` for stdin.
        file: String,
        /// The cards are new: add them to your collection too.
        #[arg(long)]
        new: bool,
    },
    /// Take copies out of a group. They stay in your collection.
    Remove {
        /// Group id, unambiguous id prefix, or name.
        group: String,
        /// Scryfall printing id, card name, or "Name (SET) 123".
        card: String,
        #[arg(short = 'n', long = "count", default_value_t = 1, value_parser = parse_count,
              conflicts_with = "all")]
        count: u32,
        /// Take every matching copy out.
        #[arg(long)]
        all: bool,
        #[command(flatten)]
        slot: SlotArgs,
    },
    /// Write a group as a card list.
    Export {
        /// Group id, unambiguous id prefix, or name.
        group: String,
        #[arg(long, value_enum, default_value_t = StyleArg::Arena)]
        style: StyleArg,
        /// Output file (default: stdout).
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Rename a group.
    Rename {
        /// Group id, unambiguous id prefix, or name.
        group: String,
        name: String,
    },
    /// Delete a group. Its cards stay in your collection.
    Delete {
        /// Group id, unambiguous id prefix, or name.
        group: String,
    },
}

pub fn run(conn: &Connection, cmd: &GroupCommand) -> Result<()> {
    match cmd {
        GroupCommand::List => {
            let all = groups::list(conn)?;
            if all.is_empty() {
                eprintln!("no groups (create one with `mooligan group new`)");
            } else {
                print_groups(&all);
            }
        }
        GroupCommand::New { name, wanted } => {
            let kind = if *wanted { Kind::Wanted } else { Kind::Owned };
            let group = groups::create(conn, name, kind)?;
            println!("created {} {}", group.id, group.name);
        }
        GroupCommand::Show {
            group,
            query,
            sort,
            limit,
        } => {
            let group = find_group(conn, group)?;
            let options = list_options(query.as_deref(), *sort, *limit);
            let page = groups::cards(conn, &group.id, &options)?;
            for e in &page.entries {
                print_entry(e);
            }
            let stats = groups::stats(conn, &group.id)?;
            eprintln!(
                "{} of {} entries; {} copies in {}, ${:.2}",
                page.entries.len(),
                page.total,
                stats.copies,
                group.name,
                stats.value_usd
            );
        }
        GroupCommand::Add {
            group,
            card,
            count,
            slot,
        } => add(conn, &find_group(conn, group)?, card, *count, slot)?,
        GroupCommand::AddAll { group, query, from } => {
            let group = find_group(conn, group)?;
            let from = from.as_deref().map(|g| find_group(conn, g)).transpose()?;
            let from = from.as_ref().map(|g| g.id.as_str());
            let query = query.as_deref().unwrap_or_default();
            let added = groups::add_matching(conn, &group.id, from, query)?;
            if added.not_owned > 0 {
                eprintln!(
                    "warning: {} of {} entries aren't in the collection",
                    added.not_owned, added.matching
                );
            }
            println!(
                "added {} copies to {} ({} entries match)",
                added.copies, group.name, added.matching
            );
        }
        GroupCommand::Import { group, file, new } => {
            let group = find_group(conn, group)?;
            if *new && group.kind == Kind::Wanted {
                bail!("{} is for cards you want, not new ones", group.name);
            }
            let from = if *new {
                ImportFrom::New
            } else {
                ImportFrom::Collection
            };
            let report = groups::import_text(conn, &group.id, &read_input(file)?, from)
                .with_context(|| format!("importing {file}"))?;
            print_report(&report);
        }
        GroupCommand::Remove {
            group,
            card,
            count,
            all,
            slot,
        } => {
            let group = find_group(conn, group)?;
            remove(conn, &group, card, (!all).then_some(*count), slot)?;
        }
        GroupCommand::Export {
            group,
            style,
            output,
        } => {
            let group = find_group(conn, group)?;
            let style = match style {
                StyleArg::Arena => Style::Arena,
                StyleArg::Mtgo => Style::Mtgo,
            };
            let exported = groups::export_text(conn, &group.id, style)?;
            for id in &exported.missing {
                eprintln!("warning: card {id} is no longer in the catalog; left out");
            }
            write_output(output.as_deref(), &exported.text)?;
        }
        GroupCommand::Rename { group, name } => {
            let group = find_group(conn, group)?;
            groups::rename(conn, &group.id, name)?;
            println!("renamed {} to {}", group.name, name.trim());
        }
        GroupCommand::Delete { group } => {
            let group = find_group(conn, group)?;
            groups::delete(conn, &group.id)?;
            println!("deleted {}", group.name);
        }
    }
    Ok(())
}

pub fn print_groups(all: &[GroupSummary]) {
    let ids: Vec<&str> = all.iter().map(|g| g.group.id.as_str()).collect();
    let n = prefix_len(&ids);
    println!(
        "{:<n$}  {:<32} {:<7} {:>6}",
        "ID", "NAME", "CARDS", "COPIES"
    );
    for g in all {
        println!(
            "{:<n$}  {:<32} {:<7} {:>6}",
            &g.group.id[..n.min(g.group.id.len())],
            g.group.name,
            g.group.kind.as_str(),
            g.copies
        );
    }
}

fn find_group(conn: &Connection, query: &str) -> Result<Group> {
    pick_group(&groups::list(conn)?, query, "mooligan group list")
}

/// The one of `all` with this id, unambiguous id prefix, or case-insensitive
/// exact name. `see` is the command that lists them.
pub fn pick_group(all: &[GroupSummary], query: &str, see: &str) -> Result<Group> {
    let q = query.trim().to_lowercase();
    let matches: Vec<&Group> = all
        .iter()
        .map(|g| &g.group)
        .filter(|g| g.name.to_lowercase() == q || (!q.is_empty() && g.id.starts_with(&q)))
        .collect();
    match matches.as_slice() {
        [] => bail!("no group matches `{}` (see `{see}`)", query.trim()),
        [g] => Ok((*g).clone()),
        many => {
            let list: Vec<String> = many
                .iter()
                .map(|g| format!("  {}  {}", g.id, g.name))
                .collect();
            bail!(
                "`{}` matches several groups:\n{}",
                query.trim(),
                list.join("\n")
            )
        }
    }
}

fn add(conn: &Connection, group: &Group, input: &str, count: u32, args: &SlotArgs) -> Result<()> {
    let card = resolve_card(conn, input)?;
    if group.kind == Kind::Wanted {
        let slot = Slot {
            card_id: card.card_id.clone(),
            finish: args.finish().or(card.finish).unwrap_or_default(),
            condition: args.condition().unwrap_or_default(),
            lang: None,
        };
        let now = groups::add(conn, &group.id, &slot, i32::try_from(count)?)?;
        println!(
            "added {count} {} to {} (now {now})",
            card.label(),
            group.name
        );
        return Ok(());
    }
    let owned = collection::entries_for_card(conn, &card.oracle_id)?;
    let owned = matching(owned, &card, args);
    if owned.is_empty() {
        bail!("no matching {} in the collection", label(&card));
    }
    let there = in_group(conn, group, &card, args)?;
    let mut left = count;
    for e in &owned {
        let already = there
            .iter()
            .find(|g| g.slot() == e.slot())
            .map_or(0, |g| g.quantity);
        let take = left.min(e.quantity.saturating_sub(already));
        if take > 0 {
            groups::add(conn, &group.id, &e.slot(), i32::try_from(take)?)?;
            left -= take;
        }
    }
    if left > 0 {
        eprintln!(
            "warning: only {} matching {} left to add",
            count - left,
            label(&card)
        );
    }
    println!("added {} {} to {}", count - left, label(&card), group.name);
    Ok(())
}

/// Take `count` copies (`None`: all) of a card out of the entries matching
/// the printing (if named), finish and condition.
fn remove(
    conn: &Connection,
    group: &Group,
    input: &str,
    count: Option<u32>,
    args: &SlotArgs,
) -> Result<()> {
    let card = match left_catalog(conn, group, input)? {
        Some(card) => card,
        None => resolve_card(conn, input)?,
    };
    let there = in_group(conn, group, &card, args)?;
    if there.is_empty() {
        bail!("no matching {} in {}", label(&card), group.name);
    }
    let present: u32 = there.iter().map(|e| e.quantity).sum();
    let wanted = count.unwrap_or(present).min(present);
    let mut left = wanted;
    for e in &there {
        let take = left.min(e.quantity);
        if take > 0 {
            groups::add(conn, &group.id, &e.slot(), -i32::try_from(take)?)?;
            left -= take;
        }
    }
    println!(
        "removed {wanted} {} from {} ({} matching left)",
        label(&card),
        group.name,
        present - wanted
    );
    Ok(())
}

/// The printing in a group with the Scryfall id `input`, if it's no longer in
/// the catalog.
fn left_catalog(conn: &Connection, group: &Group, input: &str) -> Result<Option<CardRef>> {
    if !is_scryfall_id(input) {
        return Ok(None);
    }
    let id = input.trim().to_ascii_lowercase();
    let entry = all_in_group(conn, group)?
        .into_iter()
        .find(|e| e.card.is_none() && e.card_id == id);
    Ok(entry.map(|e| CardRef {
        card_id: e.card_id,
        oracle_id: e.oracle_id,
        name: id,
        set_code: String::new(),
        collector_number: String::new(),
        exact_printing: true,
        finish: None,
    }))
}

fn all_in_group(conn: &Connection, group: &Group) -> Result<Vec<CollectionEntry>> {
    let all = ListOptions {
        limit: usize::MAX,
        ..ListOptions::default()
    };
    Ok(groups::cards(conn, &group.id, &all)?.entries)
}

/// What a group has of a card.
fn in_group(
    conn: &Connection,
    group: &Group,
    card: &CardRef,
    args: &SlotArgs,
) -> Result<Vec<CollectionEntry>> {
    let entries = all_in_group(conn, group)?
        .into_iter()
        .filter(|e| e.oracle_id == card.oracle_id);
    Ok(matching(entries.collect(), card, args))
}

fn label(card: &CardRef) -> String {
    // One that has left the catalog has no set.
    if card.exact_printing && !card.set_code.is_empty() {
        card.label()
    } else {
        card.name.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_a_printing_that_left_the_catalog() {
        let conn = mooligan_core::db::open_user_in_memory().unwrap();
        let wish = groups::create(&conn, "Wishlist", Kind::Wanted).unwrap();
        let id = "0a1b2c3d-0000-4000-8000-000000000001";
        conn.execute(
            "INSERT INTO group_cards (id, group_id, card_id, oracle_id, finish, condition, lang,
                                      quantity, created_at, updated_at)
             VALUES ('1', ?1, ?2, 'o', 'nonfoil', 'nm', 'en', 3, 1, 1)",
            [wish.id.as_str(), id],
        )
        .unwrap();
        let args = SlotArgs::default();
        let left = || groups::stats(&conn, &wish.id).unwrap().copies;
        remove(&conn, &wish, &id.to_uppercase(), Some(1), &args).unwrap();
        assert_eq!(left(), 2);
        remove(&conn, &wish, id, None, &args).unwrap();
        assert_eq!(left(), 0);
        assert!(remove(&conn, &wish, id, None, &args).is_err());
    }
}

mod collection;
mod common;
mod deck;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use mooligan_core::{catalog, db, search};
use rusqlite::Connection;

/// Mooligan dev CLI.
#[derive(Parser)]
struct Cli {
    /// Card catalog database path.
    #[arg(long, global = true, default_value = "data/mooligan.sqlite")]
    db: PathBuf,
    /// User database (decks, collection). Defaults to `user.sqlite` in the
    /// directory of --db.
    #[arg(long, global = true)]
    user_db: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Download (unless --file is given) and import Scryfall bulk data.
    Import {
        /// Import this local bulk JSON file instead of downloading.
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = Kind::Default)]
        kind: Kind,
        /// Scryfall set list (`/sets` JSON) to import with --file. Defaults
        /// to the newest `sets-*.json` next to the database, if any.
        #[arg(long, requires = "file")]
        sets: Option<PathBuf>,
    },
    /// Search the local catalog, e.g. `mooligan search 't:creature c:g cmc<=3'`.
    Search {
        #[arg(allow_hyphen_values = true)]
        query: String,
        #[arg(long, default_value_t = 25)]
        limit: usize,
        /// Show every printing instead of one per card.
        #[arg(long)]
        prints: bool,
        /// Only printings in your collection.
        #[arg(long)]
        owned: bool,
    },
    /// Decks: create, edit, import/export, legality.
    Deck {
        #[command(subcommand)]
        command: deck::DeckCommand,
    },
    /// Your card collection.
    Collection {
        #[command(subcommand)]
        command: collection::CollectionCommand,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Kind {
    Default,
    Oracle,
    /// Every language (`all_cards`). Very large.
    All,
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode> {
    let cli = Cli::parse();
    match cli.command {
        Command::Import { file, kind, sets } => {
            let mut conn = open_catalog(&cli.db)?;
            import(&mut conn, &cli.db, file, kind, sets)?;
        }
        Command::Search {
            ref query,
            limit,
            prints,
            owned,
        } => {
            let conn = if owned {
                open_user(&cli)?
            } else {
                open_catalog(&cli.db)?
            };
            let opts = search::SearchOptions {
                limit,
                all_prints: prints,
                owned_only: owned,
            };
            let started = std::time::Instant::now();
            let results = search::search(&conn, query, &opts)?;
            for c in &results.cards {
                println!(
                    "{:<40} {:<16} {:<5} {}",
                    c.name,
                    c.mana_cost.as_deref().unwrap_or(""),
                    c.set_code,
                    c.type_line.as_deref().unwrap_or("")
                );
            }
            eprintln!(
                "{}{} results in {:.1?}",
                results.cards.len(),
                if results.has_more { "+" } else { "" },
                started.elapsed()
            );
        }
        Command::Deck { ref command } => return deck::run(&open_user(&cli)?, command),
        Command::Collection { ref command } => {
            collection::run(&open_user(&cli)?, command)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// The catalog, opened read-write and migrated (for `import` and `search`).
fn open_catalog(path: &Path) -> Result<Connection> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    db::open(path).with_context(|| format!("opening catalog {}", path.display()))
}

/// The user database with the catalog attached read-only.
fn open_user(cli: &Cli) -> Result<Connection> {
    let user = match &cli.user_db {
        Some(p) => p.clone(),
        None => cli.db.with_file_name("user.sqlite"),
    };
    if let Some(dir) = user.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("creating directory {}", dir.display()))?;
    }
    db::open_user(&user, &cli.db).with_context(|| {
        format!(
            "opening user database {} (catalog {})",
            user.display(),
            cli.db.display()
        )
    })
}

fn import(
    conn: &mut Connection,
    db_path: &Path,
    file: Option<PathBuf>,
    kind: Kind,
    sets: Option<PathBuf>,
) -> Result<()> {
    let dir = match db_path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let (path, sets) = match file {
        Some(p) => (p, sets.or_else(|| catalog::newest_sets_file(dir))),
        None => {
            let kind = match kind {
                Kind::Default => catalog::BulkKind::DefaultCards,
                Kind::Oracle => catalog::BulkKind::OracleCards,
                Kind::All => catalog::BulkKind::AllCards,
            };
            let cards = catalog::download(kind, dir)?;
            // The set list is optional for search (`b:`, `st:` on
            // sets); don't lose the cards over it.
            let sets = catalog::download_sets(dir)
                .inspect_err(|e| eprintln!("warning: set list download failed: {e}"))
                .ok()
                .or_else(|| catalog::newest_sets_file(dir));
            (cards, sets)
        }
    };
    let started = std::time::Instant::now();
    let stats = catalog::import_file(conn, &path)?;
    println!(
        "imported {} cards, {} faces in {:.1?}",
        stats.cards,
        stats.faces,
        started.elapsed()
    );
    match sets {
        Some(sets) => {
            let n = catalog::import_sets(conn, &sets)?;
            println!("imported {n} sets from {}", sets.display());
        }
        None => eprintln!("no set list found; the sets table is unchanged"),
    }
    Ok(())
}

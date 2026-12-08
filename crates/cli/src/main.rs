use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use mooligan_core::{catalog, db, search};

/// Mooligan dev CLI.
#[derive(Parser)]
struct Cli {
    /// SQLite database path.
    #[arg(long, global = true, default_value = "data/mooligan.sqlite")]
    db: PathBuf,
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
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Kind {
    Default,
    Oracle,
    /// Every language (`all_cards`). Very large.
    All,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Some(dir) = cli.db.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut conn = db::open(&cli.db)?;

    match cli.command {
        Command::Import { file, kind, sets } => {
            let dir = cli.db.parent().unwrap_or(std::path::Path::new("."));
            let dir = if dir.as_os_str().is_empty() {
                std::path::Path::new(".")
            } else {
                dir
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
            let stats = catalog::import_file(&mut conn, &path)?;
            println!(
                "imported {} cards, {} faces in {:.1?}",
                stats.cards,
                stats.faces,
                started.elapsed()
            );
            match sets {
                Some(sets) => {
                    let n = catalog::import_sets(&mut conn, &sets)?;
                    println!("imported {n} sets from {}", sets.display());
                }
                None => eprintln!("no set list found; the sets table is unchanged"),
            }
        }
        Command::Search {
            query,
            limit,
            prints,
        } => {
            let opts = search::SearchOptions {
                limit,
                all_prints: prints,
                ..Default::default()
            };
            let started = std::time::Instant::now();
            let results = search::search(&conn, &query, &opts)?;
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
    }
    Ok(())
}

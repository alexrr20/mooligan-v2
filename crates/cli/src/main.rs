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
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Some(dir) = cli.db.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut conn = db::open(&cli.db)?;

    match cli.command {
        Command::Import { file, kind } => {
            let path = match file {
                Some(p) => p,
                None => {
                    let kind = match kind {
                        Kind::Default => catalog::BulkKind::DefaultCards,
                        Kind::Oracle => catalog::BulkKind::OracleCards,
                    };
                    let dir = cli.db.parent().unwrap_or(std::path::Path::new("."));
                    catalog::download(kind, dir)?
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
        }
        Command::Search { query, limit, prints } => {
            let opts = search::SearchOptions { limit, all_prints: prints };
            let started = std::time::Instant::now();
            let results = search::search(&conn, &query, &opts)?;
            for c in &results {
                println!(
                    "{:<40} {:<16} {:<5} {}",
                    c.name,
                    c.mana_cost.as_deref().unwrap_or(""),
                    c.set_code,
                    c.type_line.as_deref().unwrap_or("")
                );
            }
            eprintln!("{} results in {:.1?}", results.len(), started.elapsed());
        }
    }
    Ok(())
}

mod account;
mod collection;
mod common;
mod deck;
mod friends;
mod group;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use rusqlite::Connection;
use scrollrack_core::buildable::Store;
use scrollrack_core::sync::TokenStore;
use scrollrack_core::{catalog, combos, db, dirs, drops, prices, refresh, search};

/// Scroll Rack dev CLI.
#[derive(Parser)]
struct Cli {
    /// Card catalog database path.
    #[arg(long, global = true, default_value_os_t = dirs::default_catalog())]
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
    /// Download Scryfall's set list and MTGJSON's list of Secret Lair drops
    /// (once a day) and import them without the cards, e.g. to pick up newly
    /// announced sets.
    Sets {
        /// Import this local `/sets` JSON instead of downloading.
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// Download (unless both files are given) and merge MTGJSON's last 90
    /// days of prices into the catalog's price history.
    Prices {
        /// Local MTGJSON `AllPrices.json(.gz)` instead of downloading.
        #[arg(long, requires = "ids")]
        file: Option<PathBuf>,
        /// Local MTGJSON `cardIdentifiers.csv(.gz)` instead of downloading.
        #[arg(long, requires = "file")]
        ids: Option<PathBuf>,
    },
    /// Download Commander Spellbook's combos (~36 MB, unless there's nothing
    /// new), for `scrollrack deck combos`.
    Combos {
        /// Local `variants.json(.gz)` instead of downloading.
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// Search the local catalog, e.g. `scrollrack search 't:creature c:g cmc<=3'`.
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
    /// Groups of cards: binders, cards for sale, wishlists.
    Group {
        #[command(subcommand)]
        command: group::GroupCommand,
    },
    /// Your account, for the same decks and collection on every device.
    /// Optional: nothing else here needs one.
    Account {
        #[command(subcommand)]
        command: account::AccountCommand,
    },
    /// Send changes to your account and get those from other devices.
    Sync,
    /// Friends: requests, blocking, and the collections they share. Needs
    /// an account.
    Friends(friends::FriendsArgs),
}

#[derive(Clone, Copy, ValueEnum)]
enum Kind {
    Default,
    Oracle,
    /// Every language (`all_cards`). Very large.
    All,
}

fn main() -> ExitCode {
    scrollrack_core::env::load_dotenv();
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
            let _lock = refresh::lock(&cli.db)?;
            let mut conn = open_catalog(&cli.db)?;
            import(&mut conn, &cli.db, file, kind, sets)?;
        }
        Command::Sets { file } => {
            let _lock = refresh::lock(&cli.db)?;
            let mut conn = open_catalog(&cli.db)?;
            match file {
                Some(file) => import_sets(&mut conn, &file)?,
                None => {
                    let dir = data_dir(&cli.db);
                    import_sets(&mut conn, &catalog::download_sets(dir)?)?;
                    update_drops(&mut conn, dir);
                }
            }
        }
        Command::Prices { file, ids } => {
            let _lock = refresh::lock(&cli.db)?;
            let mut conn = open_catalog(&cli.db)?;
            let files = match (file, ids) {
                (Some(prices), Some(identifiers)) => prices::Files {
                    prices,
                    identifiers,
                },
                _ => {
                    eprintln!("fetching today's MTGJSON prices (~60 MB, once a day)…");
                    prices::download(data_dir(&cli.db))?
                }
            };
            let started = std::time::Instant::now();
            let stats = prices::import(&mut conn, &files)?;
            println!(
                "price history for {} printings ({} series, MTGJSON {}) in {:.1?}; {} MTGJSON cards not in the catalog",
                stats.cards,
                stats.series,
                stats.source_date,
                started.elapsed(),
                stats.skipped
            );
        }
        Command::Combos { ref file } => {
            let path = user_path(&cli).with_file_name(combos::Store::FILE);
            update_combos(&path, file.as_deref())?;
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
        Command::Deck { ref command } => {
            let user = user_path(&cli);
            let stores = deck::Stores {
                archidekt: user.with_file_name(Store::FILE),
                combos: user.with_file_name(combos::Store::FILE),
            };
            let tokens = TokenStore::for_database(&user);
            return deck::run(&open_user(&cli)?, &stores, &tokens, command);
        }
        Command::Collection { ref command } => {
            collection::run(&open_user(&cli)?, command)?;
        }
        Command::Group { ref command } => group::run(&open_user(&cli)?, command)?,
        Command::Account { ref command } => {
            let conn = open_user(&cli)?;
            let tokens = TokenStore::for_database(&user_path(&cli));
            account::run(&conn, &tokens, command)?;
        }
        Command::Sync => {
            let conn = open_user(&cli)?;
            account::sync(&conn, &TokenStore::for_database(&user_path(&cli)))?;
        }
        Command::Friends(ref args) => {
            let conn = open_user(&cli)?;
            friends::run(&conn, &TokenStore::for_database(&user_path(&cli)), args)?;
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

/// The directory downloads go to: the catalog's.
fn data_dir(db_path: &Path) -> &Path {
    match db_path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    }
}

fn user_path(cli: &Cli) -> PathBuf {
    match &cli.user_db {
        Some(p) => p.clone(),
        None => cli.db.with_file_name("user.sqlite"),
    }
}

/// The user database with the catalog attached read-only.
fn open_user(cli: &Cli) -> Result<Connection> {
    let user = user_path(cli);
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

fn update_combos(path: &Path, file: Option<&Path>) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    struct Local<'a>(&'a Path);
    impl combos::Source for Local<'_> {
        fn get(&self, _: Option<&str>) -> Result<Option<combos::Download>, combos::Error> {
            combos::open_file(self.0).map(Some)
        }
    }
    let mut store = combos::Store::open(path)?;
    let started = std::time::Instant::now();
    let progress = |read: u32| {
        if read.is_multiple_of(20_000) {
            eprintln!("{read} combos…");
        }
    };
    let new = match file {
        Some(file) => combos::update(&mut store, &Local(file), progress)?,
        None => {
            eprintln!("asking Commander Spellbook for its combos (~36 MB if there are new ones)…");
            combos::update(&mut store, &combos::CommanderSpellbook, progress)?
        }
    };
    if let Some(info) = store.info()? {
        println!(
            "{} combos from {}, as of {} ({}, {:.1?})",
            info.combos,
            combos::SITE_URL,
            info.made.as_deref().unwrap_or("an unknown date"),
            if new { "updated" } else { "nothing new" },
            started.elapsed()
        );
    }
    Ok(())
}

fn import_sets(conn: &mut Connection, file: &Path) -> Result<()> {
    let n = catalog::import_sets(conn, file)?;
    println!("imported {n} sets from {}", file.display());
    Ok(())
}

/// Drops only sort Secret Lair cards on the Sets tab: failing to get them isn't
/// worth failing for, and the ones from last time are kept.
fn update_drops(conn: &mut Connection, dir: &Path) {
    match drops::download(dir).and_then(|file| drops::import(conn, &file)) {
        Ok(n) => println!("imported {n} Secret Lair drops"),
        Err(e) => eprintln!("warning: updating the Secret Lair drops failed: {e}"),
    }
}

fn import(
    conn: &mut Connection,
    db_path: &Path,
    file: Option<PathBuf>,
    kind: Kind,
    sets: Option<PathBuf>,
) -> Result<()> {
    let dir = data_dir(db_path);
    let online = file.is_none();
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
        Some(sets) => import_sets(conn, &sets)?,
        None => eprintln!("no set list found; the sets table is unchanged"),
    }
    if online {
        update_drops(conn, dir);
    }
    Ok(())
}

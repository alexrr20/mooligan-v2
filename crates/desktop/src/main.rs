//! Scroll Rack desktop app (GPUI).

// Without this, Windows opens a terminal behind the app. Debug builds keep it,
// to show what they print.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod account_dialog;
mod app;
mod art_picker;
mod buildable_view;
mod card_data;
mod card_detail;
mod card_grid;
mod catalog;
mod categories;
mod collection_view;
mod combos;
mod deck_editor;
mod deck_name;
mod deck_stats;
mod decks_view;
mod dialogs;
mod filter_bar;
mod foil;
mod fonts;
mod friends;
mod friends_view;
mod home_view;
mod image_cache;
mod mana;
mod preferences;
mod price_chart;
mod profile_view;
mod public_view;
mod query_box;
mod search_view;
mod set_page;
mod sets_view;
mod settings_view;
mod shopping_dialog;
mod sign_in;
mod sync;
#[cfg(test)]
mod tests;
mod ui;
mod updates;
mod user_data;
mod username_dialog;

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::{Parser, ValueEnum as _};
use gpui_kit::{
    App, AppContext as _, Bounds, Menu, MenuItem, WindowBounds, WindowOptions, actions, px, size,
};
use scrollrack_core::buildable::{Archidekt, Store};
use scrollrack_core::combos::CommanderSpellbook;
use scrollrack_core::news::Feed;
use scrollrack_core::refresh::Online;
use scrollrack_core::sync::{TokenStore, client};

use crate::app::{ScrollRackApp, Startup, Tab};
use crate::buildable_view::DeckSource;
use crate::catalog::Catalog;
use crate::user_data::UserData;

/// Scroll Rack, an MTG companion.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Card catalog (SQLite). The app offers to download it if it's missing.
    #[arg(long, env = "SCROLLRACK_DB", default_value_os_t = scrollrack_core::dirs::default_catalog())]
    db: PathBuf,
    /// Your decks and collection (SQLite; created if missing). Defaults to
    /// `user.sqlite` next to the catalog.
    #[arg(long, env = "SCROLLRACK_USER_DB")]
    user_db: Option<PathBuf>,
    /// Account server to sign in to. Only used for accounts; nothing is sent
    /// to it until you sign in.
    #[arg(long, env = client::SERVER_ENV, value_name = "URL")]
    server: Option<String>,
    /// Open this tab when the window opens, rather than the one picked in the
    /// settings.
    #[arg(long, value_enum)]
    tab: Option<TabArg>,
    /// Open the deck with this id when the window opens.
    #[arg(long)]
    deck: Option<String>,
    /// Import this deck list file through the import dialog at launch (dev
    /// aid for checking the import flow).
    #[arg(long, hide = true)]
    import_deck: Option<PathBuf>,
    /// Search for this when the window opens.
    #[arg(long)]
    query: Option<String>,
    /// Open the card with this Scryfall id when the window opens.
    #[arg(long)]
    card: Option<String>,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum TabArg {
    Home,
    Search,
    Decks,
    Collection,
    Friends,
    Sets,
    Settings,
}

impl Args {
    /// What to open the app with again after an update, for the same data and
    /// account server. That can be in another directory.
    fn again(&self) -> Vec<OsString> {
        let mut args = Vec::new();
        if self.db != scrollrack_core::dirs::default_catalog() {
            args.push(arg("--db", absolute(&self.db)));
        }
        if let Some(path) = &self.user_db {
            args.push(arg("--user-db", absolute(path)));
        }
        if let Some(server) = &self.server {
            args.push(arg("--server", server));
        }
        args
    }

    /// The same as these, for when an update is installed before the window
    /// opens.
    fn all(&self) -> Vec<OsString> {
        let mut args = self.again();
        if let Some(tab) = self.tab.and_then(|tab| tab.to_possible_value()) {
            args.push(arg("--tab", tab.get_name()));
        }
        if let Some(path) = &self.import_deck {
            args.push(arg("--import-deck", absolute(path)));
        }
        let texts = [
            ("--deck", &self.deck),
            ("--query", &self.query),
            ("--card", &self.card),
        ];
        for (name, text) in texts {
            args.extend(text.as_ref().map(|text| arg(name, text)));
        }
        args
    }
}

/// In one, as a value can start with a dash.
fn arg(name: &str, value: impl AsRef<OsStr>) -> OsString {
    let mut arg = OsString::from(name);
    arg.push("=");
    arg.push(value);
    arg
}

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

actions!(scrollrack, [Quit]);

fn main() {
    // Before anything looks at the arguments, which can be the installer's.
    let installed = updates::start();
    scrollrack_core::env::load_dotenv();
    let args = Args::parse();
    if let Some(installed) = &installed {
        installed.install_waiting(args.all());
    }
    let updates = installed.and_then(|installed| installed.source(args.again()));
    let catalog = Catalog::open(&args.db);
    let server = args
        .server
        .filter(|s| !s.trim().is_empty())
        .or_else(client::default_server);
    // The user database attaches the catalog, so it needs one.
    let path = args.user_db.clone().unwrap_or_else(|| {
        args.db.parent().map_or_else(
            || PathBuf::from("user.sqlite"),
            |dir| dir.join("user.sqlite"),
        )
    });
    let source = DeckSource {
        site: Arc::new(Archidekt),
        store: path.with_file_name(Store::FILE),
    };
    let combos = path.with_file_name(scrollrack_core::combos::Store::FILE);
    let user = Box::new({
        let catalog = args.db.clone();
        move || {
            let user =
                UserData::open(&path, &catalog).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok((
                user,
                sync::Config::new(server, TokenStore::for_database(&path)),
            ))
        }
    });
    let startup = Startup {
        query: args.query,
        card: args.card,
        tab: args.tab.map(|t| match t {
            TabArg::Home => Tab::Home,
            TabArg::Search => Tab::Search,
            TabArg::Decks => Tab::Decks,
            TabArg::Collection => Tab::Collection,
            TabArg::Friends => Tab::Friends,
            TabArg::Sets => Tab::Sets,
            TabArg::Settings => Tab::Settings,
        }),
        deck: args.deck,
        import_deck: args.import_deck.as_deref().and_then(|p| {
            match scrollrack_core::decklist::read_file(p) {
                Ok(text) => Some(text),
                Err(e) => {
                    eprintln!("can't read {}: {e}", p.display());
                    None
                }
            }
        }),
    };

    // `Assets` bundles the icons the components draw (e.g. the search box's
    // clear button); without it they render blank.
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            fonts::init(cx);
            image_cache::init(cx);
            user_data::init(cx);
            cx.set_global(source);
            combos::init(Arc::new(CommanderSpellbook), combos, cx);
            let known = catalog.as_ref().ok().cloned();
            card_data::init(Arc::new(Online), args.db, known, cx);
            if let Some(source) = updates {
                updates::init(source, cx);
            }

            app::bind_keys(cx);
            cx.bind_keys([app::shortcut("q", Quit, cx)]);
            cx.on_action(|_: &Quit, cx| cx.quit());
            cx.set_menus(vec![Menu {
                name: "Scroll Rack".into(),
                items: vec![
                    MenuItem::action("Settings…", app::ShowSettings),
                    MenuItem::separator(),
                    MenuItem::action("Quit Scroll Rack", Quit),
                ],
                disabled: false,
            }]);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            // The app draws its own title bar (see `app::title_bar`).
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1280.), px(860.)),
                    cx,
                ))),
                window_min_size: Some(size(px(app::MIN_WINDOW_WIDTH), px(480.))),
                ..app::window_options()
            };
            // The window opens asynchronously; `open_window` wraps the view in
            // the component library's `Root`.
            let opened = gpui_kit::open_window(options, cx, |window, cx| {
                let news = Feed::new(image_cache::cache_dir().join("news.json"));
                cx.new(|cx| ScrollRackApp::new(catalog, user, news, startup, window, cx))
            });
            cx.spawn(async move |cx| {
                if let Err(e) = opened.await {
                    eprintln!("failed to open the main window: {e}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
            cx.activate(true);
        });
}

#[cfg(test)]
mod args_tests {
    use super::*;

    #[test]
    fn an_update_opens_the_app_with_the_same_arguments() {
        let given = [
            "scrollrack",
            "--db=catalog.sqlite",
            "--user-db=my data/user.sqlite",
            "--server=http://localhost:1",
            "--tab=decks",
            "--import-deck=deck.txt",
            "--deck=d",
            "--query=-t:elf c:g",
            "--card=c",
        ];
        let args = Args::parse_from(given);
        let here = std::env::current_dir().unwrap();
        let all = args.all();
        let again = Args::parse_from(
            [OsString::from("scrollrack")]
                .into_iter()
                .chain(all.clone()),
        );
        assert_eq!(again.db, here.join("catalog.sqlite"));
        assert_eq!(again.user_db, Some(here.join("my data/user.sqlite")));
        assert_eq!(again.import_deck, Some(here.join("deck.txt")));
        assert_eq!(again.query.as_deref(), Some("-t:elf c:g"));
        assert_eq!(all.len(), given.len() - 1);
        assert_eq!(again.all(), all);
        // After a restart from within, only the data is the same.
        assert_eq!(args.again(), all[..3]);
    }
}

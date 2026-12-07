//! Mooligan desktop app (GPUI).

mod app;
mod card_detail;
mod card_grid;
mod catalog;
mod image_cache;
mod search_view;

use std::path::PathBuf;

use clap::Parser;
use gpui_kit::{
    App, AppContext as _, Bounds, KeyBinding, Menu, MenuItem, TitlebarOptions, WindowBounds,
    WindowOptions, actions, px, size,
};

use crate::app::{MooliganApp, Startup};
use crate::catalog::Catalog;

/// Mooligan, an MTG companion.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Card catalog (SQLite) created by `mooligan import`.
    #[arg(long, env = "MOOLIGAN_DB", default_value = "data/mooligan.sqlite")]
    db: PathBuf,
    /// Search for this when the window opens.
    #[arg(long)]
    query: Option<String>,
    /// Open the card with this Scryfall id when the window opens.
    #[arg(long)]
    card: Option<String>,
}

actions!(mooligan, [Quit]);

fn main() {
    let args = Args::parse();
    let catalog = Catalog::open(&args.db);
    let startup = Startup {
        query: args.query,
        card: args.card,
    };

    // `Assets` bundles the icons the components draw (e.g. the search box's
    // clear button); without it they render blank.
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            image_cache::init(cx);

            cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
            cx.on_action(|_: &Quit, cx| cx.quit());
            cx.set_menus(vec![Menu {
                name: "Mooligan".into(),
                items: vec![MenuItem::action("Quit Mooligan", Quit)],
                disabled: false,
            }]);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let options = WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("Mooligan".into()),
                    ..Default::default()
                }),
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1280.), px(860.)),
                    cx,
                ))),
                window_min_size: Some(size(px(720.), px(480.))),
                ..Default::default()
            };
            // The window opens asynchronously; `open_window` wraps the view in
            // the component library's `Root`.
            let opened = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| MooliganApp::new(catalog, startup, window, cx))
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

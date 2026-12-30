//! Commander Spellbook's combos, for the decks: getting them, which goes on
//! whatever is shown meanwhile. See [`scrollrack_core::combos`].

use std::path::PathBuf;
use std::sync::Arc;

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui_kit::{App, AppContext as _, Context, Entity, Global, SharedString, Task};
use scrollrack_core::combos::{self, Source, Store};

use crate::catalog::guard;

pub struct Combos {
    source: Arc<dyn Source + Send + Sync>,
    /// The file for [`Store`].
    pub store: PathBuf,
    /// Goes up when there are other combos than before.
    pub version: u64,
    /// How many were read, while they're being gotten.
    pub progress: Option<u32>,
    /// Why there aren't any new ones.
    pub error: Option<SharedString>,
    update: Option<Task<()>>,
}

struct GlobalCombos(Entity<Combos>);

impl Global for GlobalCombos {}

/// Without this decks have no combos.
pub fn init(source: Arc<dyn Source + Send + Sync>, store: PathBuf, cx: &mut App) {
    let combos = cx.new(|_| Combos {
        source,
        store,
        version: 0,
        progress: None,
        error: None,
        update: None,
    });
    cx.set_global(GlobalCombos(combos));
}

impl Combos {
    pub fn global(cx: &App) -> Option<Entity<Combos>> {
        cx.try_global::<GlobalCombos>().map(|g| g.0.clone())
    }

    /// Get the newest ones, unless that's going on already.
    pub fn update(&mut self, cx: &mut Context<Self>) {
        if self.progress.is_some() {
            return;
        }
        self.progress = Some(0);
        self.error = None;
        cx.notify();
        let (source, path) = (self.source.clone(), self.store.clone());
        let (said, mut progress) = mpsc::unbounded();
        let work = cx.background_spawn(async move {
            guard(|| {
                let mut store = Store::open(&path)?;
                combos::update(&mut store, &*source, |read| {
                    let _ = said.unbounded_send(read);
                })
            })
            .map_err(|e| e.to_string())
        });
        self.update = Some(cx.spawn(async move |this, cx| {
            // Ends when the work does, which drops the other end.
            while let Some(read) = progress.next().await {
                let _ = this.update(cx, |this, cx| {
                    this.progress = Some(read);
                    cx.notify();
                });
            }
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.progress = None;
                match result {
                    // Even with nothing new, it's as of now.
                    Ok(_) => this.version += 1,
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        }));
    }
}

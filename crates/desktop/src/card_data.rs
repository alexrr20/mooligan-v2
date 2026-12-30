//! Keeps the card data up to date while the app is open, see
//! [`scrollrack_core::refresh`] for when and how. It all happens in the
//! background: views go on with the data there was and load again once there's
//! more recent data. What goes wrong is only told on the settings page.
//!
//! Without a catalog to begin with it waits to be asked for one, see
//! [`crate::app`].

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui_kit::{App, AppContext as _, Context, Entity, Global, SharedString, Task};
use scrollrack_core::catalog::Bytes;
use scrollrack_core::refresh::{self, Imported, Part, Source, Stage, State};

use crate::catalog::{Catalog, OpenError, guard};
use crate::preferences::Preferences;
use crate::user_data::{Revision, run};

/// Wait this long after the start: the app has other things to load first.
const START_DELAY: Duration = Duration::from_secs(10);
/// Look at least this often whether something is due. Timers stand still while
/// the computer sleeps.
const LONGEST_SLEEP: Duration = Duration::from_secs(60 * 60);
/// Look again after something went wrong, not any sooner even if that couldn't be
/// noted in the catalog.
const AFTER_ERROR: Duration = Duration::from_secs(15 * 60);

/// What's going on.
struct Running {
    part: Part,
    stage: Stage,
    /// The parts after this one.
    then: VecDeque<Part>,
}

impl Running {
    /// About to update these.
    fn new(mut parts: VecDeque<Part>) -> Option<Self> {
        Some(Running {
            part: parts.pop_front()?,
            stage: Stage::Downloading(Bytes::default()),
            then: parts,
        })
    }
}

pub struct CardData {
    /// `None` until there is one.
    catalog: Option<Catalog>,
    /// The catalog's file.
    path: PathBuf,
    source: Arc<dyn Source + Send + Sync>,
    /// Whether the user wants this to happen on its own.
    automatic: bool,
    running: Option<Running>,
    /// How the last update of each part went, if there's something to say.
    notes: [Option<SharedString>; 2],
    /// Whether any of that is about a failure.
    failed: bool,
    /// Of what the views show.
    imported: Option<Imported>,
    /// Looking up what's due, or updating it.
    work: Option<Task<()>>,
    /// Until the next look.
    timer: Option<Task<()>>,
}

struct GlobalCardData(Entity<CardData>);

impl Global for GlobalCardData {}

/// Without this the card data stays as it is. Comes before the views load
/// anything, to notice what changes after that.
pub fn init(
    source: Arc<dyn Source + Send + Sync>,
    path: PathBuf,
    catalog: Option<Catalog>,
    cx: &mut App,
) {
    let imported = (catalog.as_ref())
        .and_then(|catalog| catalog.refresh_state().ok())
        .map(|state| state.imported());
    let data = cx.new(|cx| {
        cx.observe_global::<Preferences>(CardData::preferences_changed)
            .detach();
        let mut this = CardData {
            catalog,
            path,
            source,
            automatic: Preferences::current(cx).card_updates,
            running: None,
            notes: Default::default(),
            failed: false,
            imported,
            work: None,
            timer: None,
        };
        this.sleep(START_DELAY, cx);
        this
    });
    cx.set_global(GlobalCardData(data));
}

impl CardData {
    pub fn global(cx: &App) -> Option<Entity<CardData>> {
        cx.try_global::<GlobalCardData>().map(|g| g.0.clone())
    }

    pub fn catalog(&self) -> Option<&Catalog> {
        self.catalog.as_ref()
    }

    /// How far the update that's going on is.
    pub fn stage(&self) -> Option<Stage> {
        self.running.as_ref().map(|running| running.stage)
    }

    /// What's going on with a part, if anything is.
    pub fn progress(&self, part: Part) -> Option<&'static str> {
        let running = self.running.as_ref()?;
        if running.then.contains(&part) {
            return Some("Up next…");
        }
        (running.part == part).then_some(match running.stage {
            Stage::Downloading(_) => "Downloading…",
            Stage::Importing => "Importing…",
        })
    }

    /// How the last update of a part went, if there's something to say.
    pub fn note(&self, part: Part) -> Option<&SharedString> {
        self.notes[part as usize].as_ref()
    }

    fn preferences_changed(&mut self, cx: &mut Context<Self>) {
        let automatic = Preferences::current(cx).card_updates;
        if automatic == self.automatic {
            return;
        }
        self.automatic = automatic;
        self.timer = None;
        if automatic && self.running.is_none() {
            self.look(None, cx);
        }
    }

    fn sleep(&mut self, time: Duration, cx: &mut Context<Self>) {
        self.timer = (self.automatic && self.catalog.is_some()).then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(time).await;
                let _ = this.update(cx, |this, cx| {
                    if this.running.is_none() {
                        this.look(None, cx);
                    }
                });
            })
        });
    }

    /// Update now, whether or not it's due. Prices are those of today too, which
    /// come with the cards.
    pub fn update_now(&mut self, part: Part, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        self.forget_notes();
        if self.catalog.is_none() {
            return self.update([Part::Cards].into(), true, cx);
        }
        self.running = Running::new(match part {
            Part::Cards => [Part::Cards].into(),
            Part::Prices => Part::ALL.into(),
        });
        self.look(Some(part), cx);
        cx.notify();
    }

    /// See what to update, and do. `asked` is what the user wants now.
    fn look(&mut self, asked: Option<Part>, cx: &mut Context<Self>) {
        self.timer = None;
        let Some(catalog) = self.catalog.clone() else {
            return;
        };
        self.work = Some(run(
            cx,
            move || catalog.refresh_state(),
            move |this, state, cx| {
                let state = match state {
                    Ok(state) => state,
                    Err(e) => {
                        let part = asked.unwrap_or(Part::Cards);
                        this.failed(part, format!("Couldn't read the card data: {e}"));
                        return this.finish(cx);
                    }
                };
                // `scrollrack import` may have been run meanwhile.
                this.loaded(&state, false, cx);
                let now = refresh::now();
                let parts = match asked {
                    None => state.due(now),
                    Some(Part::Cards) => vec![Part::Cards],
                    Some(Part::Prices) => state.wanted(now),
                };
                if parts.is_empty() {
                    return this.sleep(state.next(now).min(LONGEST_SLEEP), cx);
                }
                this.forget_notes();
                if asked == Some(Part::Prices) && !parts.contains(&Part::Prices) {
                    this.note_that(Part::Prices, "Already updated today.");
                }
                this.update(parts.into(), asked.is_some(), cx);
            },
        ));
    }

    /// Update one part after the other.
    fn update(&mut self, mut parts: VecDeque<Part>, asked: bool, cx: &mut Context<Self>) {
        // It may have been turned off since.
        let running = Running::new(parts.clone()).filter(|_| asked || self.automatic);
        let Some(part) = running.as_ref().map(|running| running.part) else {
            return self.finish(cx);
        };
        parts.pop_front();
        self.running = running;
        cx.notify();
        let (catalog, source, path) =
            (self.catalog.clone(), self.source.clone(), self.path.clone());
        let first = catalog.is_none();
        let (said, mut stages) = mpsc::unbounded();
        let work = cx.background_spawn(async move {
            let result = guard(|| {
                refresh::update(&path, &*source, part, |stage| {
                    let _ = said.unbounded_send(stage);
                })
            });
            let result = result.map_err(|e| e.to_string());
            let catalog = match catalog {
                Some(catalog) => catalog,
                None => match result.clone().and_then(|_| open(&path)) {
                    Ok(catalog) => catalog,
                    Err(e) => return (Err(e), None, None),
                },
            };
            let state = catalog.refresh_state().ok();
            (result, Some(catalog), state)
        });
        self.work = Some(cx.spawn(async move |this, cx| {
            // Ends when the work does, which drops the other end.
            while let Some(stage) = stages.next().await {
                let _ = this.update(cx, |this, cx| {
                    if let Some(running) = &mut this.running {
                        running.stage = stage;
                    }
                    cx.notify();
                });
            }
            let (result, catalog, state) = work.await;
            let _ = this.update(cx, |this, cx| {
                this.catalog = catalog;
                if let Some(state) = state {
                    this.loaded(&state, result == Ok(true), cx);
                }
                match result {
                    Ok(true) => {}
                    Ok(false) if asked => this.note_that(part, "There's nothing newer yet."),
                    Ok(false) => {}
                    Err(e) => {
                        let what = match (part, first) {
                            (_, true) => "download the card data",
                            (Part::Cards, _) => "update the cards",
                            (Part::Prices, _) => "update the price history",
                        };
                        this.failed(part, format!("Couldn't {what}: {e}"));
                    }
                }
                this.update(parts, asked, cx);
                if first {
                    // The app opens now. The price history comes later.
                    this.sleep(START_DELAY, cx);
                }
            });
        }));
    }

    /// Have the views load again if the catalog isn't the one they know.
    fn loaded(&mut self, state: &State, changed: bool, cx: &mut Context<Self>) {
        let imported = state.imported();
        let before = self.imported.replace(imported);
        if changed || before.is_some_and(|before| before != imported) {
            Revision::catalog_changed(cx);
        }
    }

    fn forget_notes(&mut self) {
        self.notes = Default::default();
        self.failed = false;
    }

    fn note_that(&mut self, part: Part, note: impl Into<SharedString>) {
        self.notes[part as usize] = Some(note.into());
    }

    fn failed(&mut self, part: Part, error: String) {
        eprintln!("card data: {error}");
        self.note_that(part, error);
        self.failed = true;
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        self.running = None;
        let pause = match self.failed {
            true => AFTER_ERROR,
            false => LONGEST_SLEEP,
        };
        self.sleep(pause, cx);
        cx.notify();
    }
}

/// Open the catalog that was just made.
fn open(path: &Path) -> Result<Catalog, String> {
    Catalog::open(path).map_err(|e| match e {
        OpenError::Failed(_, e) => e,
        OpenError::Missing(_) | OpenError::Empty(_) | OpenError::Outdated(_) => {
            "there were no cards in it".to_string()
        }
    })
}

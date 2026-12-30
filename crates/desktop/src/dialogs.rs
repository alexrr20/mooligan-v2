//! Dialogs: new deck, new group, import (deck, collection or group),
//! rename/duplicate, and confirmations. Each form is an entity rendered inside a dialog; it does
//! its own (background) work and emits [`FormEvent`] when it's done.

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::{
    ActiveTheme as _, IconName, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FontWeight, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, PathPromptOptions, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, px,
};
use scrollrack_core::collection::ImportMode;
use scrollrack_core::deck_sites::{self, Link, SiteDeck};
use scrollrack_core::decklist::{self, Exported, ImportReport, ParsedEntry};
use scrollrack_core::groups::{ImportFrom, Kind};

use crate::preferences::Preferences;
use crate::ui::{self, DialogPresentation as _};
use crate::user_data::{Revision, UserData, run_in, write_in};

/// Lines of one kind that a report shows; a file can have thousands.
const MAX_REPORTED: usize = 100;

pub enum FormEvent {
    /// A deck was created (new or imported); open it.
    OpenDeck(String),
}

/// What an import form imports into.
#[derive(Clone)]
pub enum ImportTarget {
    /// A new deck.
    NewDeck,
    /// Replace the cards of an existing deck.
    Deck {
        id: String,
        name: String,
    },
    Collection,
    /// Add to a group.
    Group {
        id: String,
        name: String,
        kind: Kind,
    },
}

enum Status {
    Editing,
    Running,
    Done(Box<ImportReport>),
    Failed(SharedString),
}

/// Gets a deck from its site. A global replaces it in tests.
#[derive(Clone, Copy)]
pub struct FetchDeck(pub fn(&Link) -> Result<SiteDeck, deck_sites::Error>);

impl Global for FetchDeck {}

/// A list from a file. It isn't put in the text box: that's not made for the
/// tens of thousands of lines a collection can have.
#[derive(Clone)]
struct ListFile {
    name: SharedString,
    text: Rc<str>,
}

/// Where the list to import comes from.
enum List {
    Text(String),
    Link(Link),
}

/// Paste a card list or a link to a deck, or pick a file, import it, and show
/// the report.
pub struct ImportForm {
    user: UserData,
    target: ImportTarget,
    name: Entity<InputState>,
    text: Entity<TextareaState>,
    /// Imported instead of the text.
    file: Option<ListFile>,
    /// Why the last file picked can't be.
    file_error: Option<SharedString>,
    /// What the text is a link to, if it's one.
    link: Option<Result<Link, deck_sites::Error>>,
    format: Option<&'static str>,
    /// The format was picked here, so it wins over the one a site says.
    format_picked: bool,
    mode: ImportMode,
    /// Where the cards of a group of owned cards come from.
    from: ImportFrom,
    status: Status,
    created: Option<String>,
    _subscription: Subscription,
}

impl EventEmitter<FormEvent> for ImportForm {}

impl ImportForm {
    fn new(
        user: UserData,
        target: ImportTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Deck name (optional)"));
        let example = match target {
            ImportTarget::NewDeck | ImportTarget::Deck { .. } => {
                "Paste a link to a deck on Archidekt or Scryfall, or a deck list, e.g.\n\nDeck\n4 Lightning Bolt (M10) 146\n4 Goblin Guide\n\nSideboard\n2 Smash to Smithereens"
            }
            ImportTarget::Collection | ImportTarget::Group { .. } => {
                "Paste a card list, e.g.\n\n4 Lightning Bolt (M10) 146\n1 Goblin Guide *F*"
            }
        };
        let text = cx.new(|cx| TextareaState::new(window, cx).placeholder(example).rows(14));
        let subscription = cx.subscribe(&text, |this: &mut Self, text, event, cx| {
            if let InputEvent::Change = event {
                this.link = deck_sites::find(&text.read(cx).value());
                this.file_error = None;
                cx.notify();
            }
        });
        let format = match &target {
            ImportTarget::NewDeck => Preferences::current(cx).format,
            _ => None,
        };
        Self {
            user,
            target,
            name,
            text,
            file: None,
            file_error: None,
            link: None,
            format,
            format_picked: false,
            mode: ImportMode::Add,
            from: ImportFrom::default(),
            status: Status::Editing,
            created: None,
            _subscription: subscription,
        }
    }

    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.file.is_none() && self.text.read(cx).value().trim().is_empty() {
            return;
        }
        if self.target_is_collection() && self.mode == ImportMode::Replace {
            // Replacing the collection deletes everything not in the list.
            let this = cx.entity().downgrade();
            window.open_alert_dialog(cx, move |alert, _, _| {
                let this = this.clone();
                alert
                    .presented()
                    .title("Replace your whole collection?")
                    .description(
                        "Every card that isn't in the list will be removed from your collection.",
                    )
                    .confirm()
                    .ok_text("Replace")
                    .on_ok(move |_, window, cx| {
                        let _ = this.update(cx, |this, cx| this.start(window, cx));
                        true
                    })
            });
            return;
        }
        self.start(window, cx);
    }

    fn target_is_collection(&self) -> bool {
        matches!(self.target, ImportTarget::Collection)
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let list = if let Some(file) = &self.file {
            List::Text(file.text.to_string())
        } else {
            let text = self.text.read(cx).value();
            match deck_sites::find(&text) {
                Some(Ok(link)) => List::Link(link),
                Some(Err(e)) => {
                    self.status = Status::Failed(e.to_string().into());
                    cx.notify();
                    return;
                }
                None => List::Text(text.to_string()),
            }
        };
        let fetch = cx.try_global::<FetchDeck>().copied();
        let fetch = fetch.map_or(deck_sites::fetch as fn(&Link) -> _, |f| f.0);
        let name = self.name.read(cx).value().trim().to_string();
        let user = self.user.clone();
        let target = self.target.clone();
        let (format, format_picked) = (self.format, self.format_picked);
        let mode = self.mode;
        let from = self.from;
        self.status = Status::Running;
        let changed = match target {
            ImportTarget::Collection | ImportTarget::Group { .. } => Revision::collection_changed,
            ImportTarget::NewDeck | ImportTarget::Deck { .. } => Revision::decks_changed,
        };
        write_in(
            window,
            cx,
            changed,
            move || -> Result<(Option<String>, ImportReport), String> {
                let mut name = (!name.is_empty()).then_some(name);
                let mut format = format;
                let text = match list {
                    List::Text(text) => text,
                    // Before the database is needed, as it can take a while.
                    List::Link(link) => {
                        let deck = fetch(&link).map_err(|e| e.to_string())?;
                        name = name.or(deck.name);
                        if !format_picked {
                            format = deck.format.or(format);
                        }
                        deck.text
                    }
                };
                match target {
                    ImportTarget::NewDeck => {
                        let name = name.as_deref();
                        let (deck, report) = user.import_deck(name, &text, format)?;
                        Ok((Some(deck.id), report))
                    }
                    ImportTarget::Deck { id, .. } => Ok((None, user.replace_deck(&id, &text)?)),
                    ImportTarget::Collection => Ok((None, user.import_collection(&text, mode)?)),
                    ImportTarget::Group { id, .. } => {
                        Ok((None, user.import_group(&id, &text, from)?))
                    }
                }
            },
            |this, result, _, cx| {
                match result {
                    Ok((created, report)) => {
                        this.created = created;
                        this.status = Status::Done(Box::new(report));
                    }
                    Err(e) => this.status = Status::Failed(e.into()),
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    /// Ask for a file with a card list.
    fn choose_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let path = match chosen.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Err(e)) => {
                    let _ = this.update(cx, |this, cx| {
                        this.file_error = Some(format!("Couldn't ask for a file: {e}").into());
                        cx.notify();
                    });
                    None
                }
                _ => None,
            };
            let Some(path) = path else { return };
            let name = file_name(&path);
            let read = cx
                .background_executor()
                .spawn(async move { decklist::read_file(&path) });
            let read = read.await;
            let _ = this.update(cx, |this, cx| {
                this.file_error = None;
                match read {
                    Ok(text) => {
                        this.file = Some(ListFile {
                            name: name.into(),
                            text: text.into(),
                        })
                    }
                    Err(e) => this.file_error = Some(format!("Can't read {name}: {e}").into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn remove_file(&mut self, cx: &mut Context<Self>) {
        self.file = None;
        cx.notify();
    }

    /// The text box, or the file in its place.
    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(file) = &self.file else {
            return Textarea::new(&self.text).h(px(300.)).into_any_element();
        };
        let theme = cx.theme();
        h_flex()
            .gap_3()
            .p_3()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(Label::new(file.name.clone()).text_sm().truncate())
                    .child(
                        Label::new(ui::plural(
                            file.text.lines().count() as u32,
                            "line",
                            "lines",
                        ))
                        .text_xs()
                        .text_color(theme.muted_foreground),
                    ),
            )
            .child(
                Button::new("import-file-remove")
                    .ghost()
                    .small()
                    .label("Remove")
                    .on_click(cx.listener(|this, _, _, cx| this.remove_file(cx))),
            )
            .into_any_element()
    }

    /// What the form makes of the list, or takes.
    fn hint(&self) -> (SharedString, bool) {
        if let Some(e) = &self.file_error {
            return (e.clone(), true);
        }
        match (&self.file, &self.link) {
            (None, Some(Ok(link))) => match link.site {
                deck_sites::Site::Closed(name) => {
                    let e = deck_sites::Error::Closed(name);
                    return (e.to_string().into(), true);
                }
                site => return (format!("Gets the deck from {}.", site.name()).into(), false),
            },
            (None, Some(Err(_))) => {
                return (
                    "Links to decks on Archidekt and Scryfall work; this isn't one.".into(),
                    true,
                );
            }
            _ => {}
        }
        let hint = match &self.target {
            ImportTarget::Deck { name, .. } => {
                format!("The cards of “{name}” will be replaced by this list.")
            }
            ImportTarget::NewDeck => {
                "Arena, MTGO and CSV lists are understood; set codes are optional.".into()
            }
            ImportTarget::Collection | ImportTarget::Group { .. } => {
                "Takes Arena and MTGO lists, and the CSV files of Moxfield, Archidekt, ManaBox \
                 and others."
                    .into()
            }
        };
        (hint.into(), false)
    }

    fn finish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Emit before closing: the subscription lives with the dialog.
        if let Some(id) = self.created.take() {
            cx.emit(FormEvent::OpenDeck(id));
        }
        window.close_dialog(cx);
    }

    /// Fill in the list and start importing it (the `--import-deck` dev
    /// flag; the form behaves as if the user had pasted and clicked).
    pub fn run_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.text.update(cx, |t, cx| t.set_value(text, window, cx));
        self.import(window, cx);
    }

    fn render_options(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        match &self.target {
            ImportTarget::NewDeck => {
                let current = self.format;
                let this = cx.entity().downgrade();
                Some(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().child(ui::text_box(&self.name)))
                        .child(
                            ui::dropdown("import-format")
                                .outline()
                                .label(ui::format_name(current))
                                .dropdown_menu(move |menu, _, _| {
                                    let this = this.clone();
                                    ui::format_menu(
                                        menu,
                                        current,
                                        "No format",
                                        move |key, _, cx| {
                                            let _ = this.update(cx, |this, cx| {
                                                this.format = key;
                                                this.format_picked = true;
                                                cx.notify();
                                            });
                                        },
                                    )
                                }),
                        )
                        .into_any_element(),
                )
            }
            ImportTarget::Deck { .. }
            | ImportTarget::Group {
                kind: Kind::Wanted, ..
            } => None,
            ImportTarget::Collection => Some(self.render_choice(
                "import-mode",
                [
                    ("Add to collection", ImportMode::Add),
                    ("Replace collection", ImportMode::Replace),
                ],
                self.mode,
                match self.mode {
                    ImportMode::Add => "Quantities are added to what you own.",
                    ImportMode::Replace => "Your collection becomes exactly this list.",
                },
                |this, mode| this.mode = mode,
                cx,
            )),
            ImportTarget::Group {
                kind: Kind::Owned, ..
            } => Some(self.render_choice(
                "import-from",
                [
                    ("Cards I have", ImportFrom::Collection),
                    ("New cards", ImportFrom::New),
                ],
                self.from,
                match self.from {
                    ImportFrom::Collection => "Takes the copies in your collection.",
                    ImportFrom::New => "Adds them to your collection too.",
                },
                |this, from| this.from = from,
                cx,
            )),
        }
    }

    /// One of two ways to import, and what the one picked does.
    fn render_choice<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        choices: [(&'static str, T); 2],
        picked: T,
        explanation: &'static str,
        pick: fn(&mut Self, T),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.entity().downgrade();
        h_flex()
            .gap_3()
            .items_center()
            .child(ui::segmented(
                id,
                &choices.map(|(label, _)| label),
                usize::from(picked == choices[1].1),
                move |i, _, cx| {
                    let _ = this.update(cx, |this, cx| {
                        pick(this, choices[i].1);
                        cx.notify();
                    });
                },
                cx,
            ))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(explanation),
            )
            .into_any_element()
    }
}

impl Render for ImportForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        match &self.status {
            Status::Done(report) => {
                let what = match &self.target {
                    ImportTarget::Collection => "your collection".to_string(),
                    ImportTarget::Group { name, .. } => format!("“{name}”"),
                    ImportTarget::NewDeck | ImportTarget::Deck { .. } => "the deck".to_string(),
                };
                let numbered = self.file.is_some() || self.link.is_none();
                let label = if self.created.is_some() {
                    "Open deck"
                } else {
                    "Done"
                };
                return v_flex()
                    .gap_3()
                    .child(render_report(report, &what, numbered, cx))
                    .child(
                        DialogFooter::new().child(
                            Button::new("import-done").primary().label(label).on_click(
                                cx.listener(|this, _, window, cx| this.finish(window, cx)),
                            ),
                        ),
                    )
                    .into_any_element();
            }
            Status::Failed(e) => {
                return v_flex()
                    .gap_3()
                    .child(
                        Label::new(format!("Import failed: {e}"))
                            .text_sm()
                            .text_color(theme.danger),
                    )
                    .child(
                        DialogFooter::new().child(
                            Button::new("import-back")
                                .label("Back")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.status = Status::Editing;
                                    cx.notify();
                                })),
                        ),
                    )
                    .into_any_element();
            }
            Status::Editing | Status::Running => {}
        }
        let running = matches!(self.status, Status::Running);
        let action = match self.target {
            ImportTarget::NewDeck => "Import deck",
            ImportTarget::Deck { .. } => "Replace cards",
            ImportTarget::Collection | ImportTarget::Group { .. } => "Import",
        };
        let (hint, problem) = self.hint();
        v_flex()
            .gap_3()
            .children(self.render_options(cx))
            .child(self.render_list(cx))
            .child(
                h_flex()
                    .gap_3()
                    .justify_between()
                    .child(Label::new(hint).flex_1().min_w_0().text_xs().text_color(
                        match problem {
                            true => cx.theme().warning,
                            false => cx.theme().muted_foreground,
                        },
                    ))
                    .child(
                        Button::new("import-file")
                            .outline()
                            .small()
                            .icon(IconName::FolderOpen)
                            .label("Choose a file…")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.choose_file(window, cx)),
                            ),
                    ),
            )
            .child(
                DialogFooter::new()
                    .child(
                        Button::new("import-cancel")
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("import-run")
                            .primary()
                            .label(action)
                            .loading(running)
                            .on_click(cx.listener(|this, _, window, cx| this.import(window, cx))),
                    ),
            )
            .into_any_element()
    }
}

/// What an import did: how many cards came in, and every line that didn't
/// make it (or made it with another printing).
///
/// `numbered`: say which lines, for a list the user can look at.
pub fn render_report(report: &ImportReport, into: &str, numbered: bool, cx: &App) -> AnyElement {
    let theme = cx.theme();
    // A line can have more than one.
    let problems = (report.unresolved.iter().map(|e| e.line))
        .chain(report.errors.iter().map(|e| e.line))
        .chain(report.short.iter().map(|s| s.line.entry.line))
        .chain(report.inexact.iter().map(|e| e.entry.line))
        .collect::<HashSet<_>>()
        .len();
    let headline = format!(
        "Imported {} into {into}.",
        ui::plural(report.cards_added, "card", "cards")
    );
    let line = |n: usize, text: String, note: String| {
        h_flex()
            .gap_2()
            .text_sm()
            .items_start()
            .when(numbered, |row| {
                row.child(
                    div()
                        .w(px(56.))
                        .flex_none()
                        .text_color(theme.muted_foreground)
                        .child(format!("Line {n}")),
                )
            })
            .child(div().flex_1().min_w_0().child(text))
            .child(
                div()
                    .flex_none()
                    .max_w(px(260.))
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(note),
            )
    };
    let mut body = v_flex().gap_1();
    if !report.unresolved.is_empty() {
        body = body.child(
            ui::section_title(
                format!("Not found in the catalog ({})", report.unresolved.len()),
                cx,
            )
            .text_color(theme.danger)
            .pt_2(),
        );
        for e in report.unresolved.iter().take(MAX_REPORTED) {
            body = body.child(line(
                e.line,
                format!("{} {}", e.quantity, e.name),
                "skipped".into(),
            ));
        }
        body = body.children(more(report.unresolved.len(), cx));
    }
    if !report.errors.is_empty() {
        body = body.child(
            ui::section_title(format!("Unreadable lines ({})", report.errors.len()), cx)
                .text_color(theme.danger)
                .pt_2(),
        );
        for e in report.errors.iter().take(MAX_REPORTED) {
            body = body.child(line(e.line, e.text.clone(), e.message.clone()));
        }
        body = body.children(more(report.errors.len(), cx));
    }
    if !report.short.is_empty() {
        body = body.child(
            ui::section_title(format!("Not enough copies ({})", report.short.len()), cx)
                .text_color(theme.warning)
                .pt_2(),
        );
        for s in report.short.iter().take(MAX_REPORTED) {
            let e = &s.line;
            body = body.child(line(
                e.entry.line,
                format!("{} {}{}", e.entry.quantity, e.name, printing(&e.entry)),
                match (s.added, s.owned) {
                    (0, 0) => "not in your collection".into(),
                    (0, _) => "already in the group".into(),
                    (n, _) => format!("only {n} left to add"),
                },
            ));
        }
        body = body.children(more(report.short.len(), cx));
    }
    if !report.inexact.is_empty() {
        body = body.child(
            ui::section_title(
                format!(
                    "Printing not found, another used ({})",
                    report.inexact.len()
                ),
                cx,
            )
            .text_color(theme.warning)
            .pt_2(),
        );
        for e in report.inexact.iter().take(MAX_REPORTED) {
            body = body.child(line(
                e.entry.line,
                format!("{}{}", e.name, printing(&e.entry)),
                "another printing".into(),
            ));
        }
        body = body.children(more(report.inexact.len(), cx));
    }
    v_flex()
        .gap_2()
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(div().size(px(8.)).rounded_full().bg(if problems == 0 {
                    theme.success
                } else {
                    theme.warning
                }))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(headline)),
        )
        .child(
            div()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(if problems == 0 {
                    "Every line was imported.".to_string()
                } else {
                    format!(
                        "{} skipped or changed; see below.",
                        ui::plural(problems as u32, "line was", "lines were")
                    )
                }),
        )
        .when(problems > 0, |this| {
            this.child(
                div()
                    .id("import-report")
                    .max_h(px(320.))
                    .overflow_y_scroll()
                    .child(body),
            )
        })
        .into_any_element()
}

/// Says how many of `n` lines a report leaves out.
#[track_caller]
fn more(n: usize, cx: &App) -> Option<AnyElement> {
    let left = n.checked_sub(MAX_REPORTED).filter(|left| *left > 0)?;
    Some(ui::muted(
        format!("and {} more", ui::count(left as u64)),
        cx,
    ))
}

/// The printing a line names, after a space: ` (M10) 146`.
fn printing(line: &ParsedEntry) -> String {
    let code = line.set_code.as_ref().map(|s| s.to_uppercase());
    let set = code.or_else(|| line.set_name.clone());
    match (set, &line.collector_number) {
        (Some(set), Some(n)) => format!(" ({set}) {n}"),
        (Some(set), None) => format!(" ({set})"),
        _ => String::new(),
    }
}

/// Say that an export left cards out.
pub fn notify_missing(missing: &[String], window: &mut Window, cx: &mut App) {
    if !missing.is_empty() {
        ui::notify_error(
            format!(
                "{} left out: not in the catalog",
                ui::plural(missing.len() as u32, "card was", "cards were")
            ),
            window,
            cx,
        );
    }
}

/// Ask where to save a card list as a CSV file, called `name` unless they
/// change it, then make and save it.
pub fn save_csv<V: 'static>(
    name: &str,
    export: impl FnOnce() -> Result<Exported, String> + Send + 'static,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    // Without what paths are made of.
    let name = name.replace(['/', '\\', ':'], "-");
    let dir = std::env::home_dir().unwrap_or_default();
    let chosen = cx.prompt_for_new_path(&dir, Some(&format!("{}.csv", name.trim())));
    cx.spawn_in(window, async move |this, cx| {
        let path = match chosen.await {
            Ok(Ok(Some(path))) => path,
            Ok(Err(e)) => {
                let _ = this.update_in(cx, |_, window, cx| {
                    ui::notify_error(format!("Couldn't ask where to save: {e}"), window, cx)
                });
                return;
            }
            _ => return,
        };
        let _ = this.update_in(cx, |_, window, cx| {
            let name = file_name(&path);
            run_in(
                window,
                cx,
                move || {
                    let exported = export()?;
                    match std::fs::write(&path, &exported.text) {
                        Ok(()) => Ok(exported.missing),
                        Err(e) => Err(format!("Couldn't save the file: {e}")),
                    }
                },
                move |_, result, window, cx| match result {
                    Ok(missing) => {
                        ui::notify_success(format!("Saved {name}"), window, cx);
                        notify_missing(&missing, window, cx);
                    }
                    Err(e) => ui::notify_error(e, window, cx),
                },
            )
            .detach();
        });
    })
    .detach();
}

fn file_name(path: &std::path::Path) -> String {
    (path.file_name()).map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

/// Open the import dialog. `on_event` gets the form's events (e.g. to open
/// a newly imported deck).
pub fn open_import(
    user: UserData,
    target: ImportTarget,
    window: &mut Window,
    cx: &mut App,
    on_event: impl Fn(&FormEvent, &mut Window, &mut App) + 'static,
) -> Entity<ImportForm> {
    let title = match &target {
        ImportTarget::NewDeck => "Import deck".to_string(),
        ImportTarget::Deck { name, .. } => format!("Replace cards of {name}"),
        ImportTarget::Collection => "Import into collection".to_string(),
        ImportTarget::Group { name, .. } => format!("Import into {name}"),
    };
    let form = cx.new(|cx| ImportForm::new(user, target, window, cx));
    let sub: Subscription = window_subscribe(&form, window, cx, on_event);
    let focus = Cell::new(true);
    let text = form.read(cx).text.clone();
    let sub = Rc::new(sub);
    let shown = form.clone();
    window.open_dialog(cx, move |dialog, window, cx| {
        let _keep = &sub;
        if focus.replace(false) {
            text.update(cx, |t, cx| t.focus(window, cx));
        }
        dialog
            .presented()
            .title(title.clone())
            .w(px(680.))
            .child(shown.clone())
    });
    form
}

fn window_subscribe<T: EventEmitter<FormEvent>>(
    entity: &Entity<T>,
    window: &mut Window,
    cx: &mut App,
    on_event: impl Fn(&FormEvent, &mut Window, &mut App) + 'static,
) -> Subscription {
    let handle = window.window_handle();
    cx.subscribe(entity, move |_, event, cx| {
        let _ = handle.update(cx, |_, window, cx| on_event(event, window, cx));
    })
}

/// Called with the entered name and format.
type SubmitFn = dyn Fn(String, Option<&'static str>, &mut Window, &mut App);

/// A name and (optionally) a format: new deck, duplicate, rename a group.
pub struct NameForm {
    name: Entity<InputState>,
    format: Option<&'static str>,
    with_format: bool,
    action: SharedString,
    submit: Rc<SubmitFn>,
    _subscription: Subscription,
}

impl NameForm {
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            return;
        }
        window.close_dialog(cx);
        (self.submit)(name, self.format, window, cx);
    }
}

impl Render for NameForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.format;
        let this = cx.entity().downgrade();
        let format = self.with_format.then(|| {
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .w(px(64.))
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("Format"),
                )
                .child(
                    ui::dropdown("name-form-format")
                        .outline()
                        .label(ui::format_name(current))
                        .dropdown_menu(move |menu, _, _| {
                            let this = this.clone();
                            ui::format_menu(menu, current, "No format", move |key, _, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    this.format = key;
                                    cx.notify();
                                });
                            })
                        }),
                )
        });
        v_flex()
            .gap_3()
            .child(ui::text_box(&self.name))
            .children(format)
            .child(
                DialogFooter::new()
                    .child(
                        Button::new("name-form-cancel")
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("name-form-ok")
                            .primary()
                            .label(self.action.clone())
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}

/// Ask for a name (and a format when `format` is `Some`), then call
/// `submit` with them.
pub fn open_name_dialog(
    title: impl Into<SharedString>,
    action: impl Into<SharedString>,
    initial: &str,
    format: Option<Option<&'static str>>,
    window: &mut Window,
    cx: &mut App,
    submit: impl Fn(String, Option<&'static str>, &mut Window, &mut App) + 'static,
) {
    let title = title.into();
    let initial = initial.to_string();
    let form = cx.new(|cx| {
        let name = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("Name");
            state.set_value(initial, window, cx);
            state
        });
        let subscription = cx.subscribe_in(
            &name,
            window,
            |this: &mut NameForm, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.submit(window, cx);
                }
            },
        );
        NameForm {
            name,
            format: format.flatten(),
            with_format: format.is_some(),
            action: action.into(),
            submit: Rc::new(submit),
            _subscription: subscription,
        }
    });
    let focus = Cell::new(true);
    let input = form.read(cx).name.clone();
    window.open_dialog(cx, move |dialog, window, cx| {
        if focus.replace(false) {
            input.update(cx, |i, cx| i.focus(window, cx));
        }
        dialog
            .presented()
            .title(title.clone())
            .w(px(420.))
            // Enter submits the form, which closes the dialog. If the dialog
            // closed itself first, the form could be gone by then.
            .on_ok(|_, _, _| false)
            .child(form.clone())
    });
}

/// Called with the entered name and kind.
type SubmitGroupFn = dyn Fn(String, Kind, &mut Window, &mut App);

/// A new group: its name, and what its cards are.
struct GroupForm {
    name: Entity<InputState>,
    kind: Kind,
    submit: Rc<SubmitGroupFn>,
    _subscription: Subscription,
}

impl GroupForm {
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            return;
        }
        window.close_dialog(cx);
        (self.submit)(name, self.kind, window, cx);
    }
}

impl Render for GroupForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let selected = Kind::ALL.iter().position(|k| *k == self.kind).unwrap_or(0);
        v_flex()
            .gap_3()
            .child(ui::text_box(&self.name))
            .child(
                v_flex()
                    .gap_2()
                    .items_start()
                    .child(ui::segmented(
                        "group-kind",
                        &Kind::ALL.map(ui::group_kind),
                        selected,
                        move |i, _, cx| {
                            let _ = this.update(cx, |this, cx| {
                                this.kind = Kind::ALL[i];
                                cx.notify();
                            });
                        },
                        cx,
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(match self.kind {
                                Kind::Owned => {
                                    "For binders, boxes or cards to sell. Holds copies from your \
                                     collection; one you remove there leaves the group too."
                                }
                                Kind::Wanted => {
                                    "For wishlists. Holds any card, and doesn't count toward your \
                                     collection."
                                }
                            }),
                    ),
            )
            .child(
                DialogFooter::new()
                    .child(
                        Button::new("group-form-cancel")
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("group-form-ok")
                            .primary()
                            .label("Create")
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}

/// Ask for a new group's name and kind, then call `submit` with them.
pub fn open_new_group(
    window: &mut Window,
    cx: &mut App,
    submit: impl Fn(String, Kind, &mut Window, &mut App) + 'static,
) {
    let form = cx.new(|cx| {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name, e.g. Trade binder"));
        let subscription = cx.subscribe_in(
            &name,
            window,
            |this: &mut GroupForm, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.submit(window, cx);
                }
            },
        );
        GroupForm {
            name,
            kind: Kind::default(),
            submit: Rc::new(submit),
            _subscription: subscription,
        }
    });
    let focus = Cell::new(true);
    let input = form.read(cx).name.clone();
    window.open_dialog(cx, move |dialog, window, cx| {
        if focus.replace(false) {
            input.update(cx, |i, cx| i.focus(window, cx));
        }
        dialog
            .presented()
            .title("New group")
            .w(px(420.))
            // As in [`open_name_dialog`].
            .on_ok(|_, _, _| false)
            .child(form.clone())
    });
}

/// Ask before doing something destructive.
pub fn confirm(
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    ok: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
    on_ok: impl Fn(&mut Window, &mut App) + 'static,
) {
    ask(
        ButtonVariant::Danger,
        title,
        description,
        ok,
        window,
        cx,
        on_ok,
    )
}

/// Ask before doing something that isn't destructive, but that the user should
/// know the consequences of.
pub fn propose(
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    ok: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
    on_ok: impl Fn(&mut Window, &mut App) + 'static,
) {
    ask(
        ButtonVariant::Primary,
        title,
        description,
        ok,
        window,
        cx,
        on_ok,
    )
}

fn ask(
    button: ButtonVariant,
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    ok: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
    on_ok: impl Fn(&mut Window, &mut App) + 'static,
) {
    let title = title.into();
    let description = description.into();
    let ok = ok.into();
    let on_ok = Rc::new(on_ok);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let on_ok = on_ok.clone();
        alert
            .presented()
            .title(title.clone())
            .description(description.clone())
            .confirm()
            .ok_text(ok.clone())
            .ok_variant(button)
            .on_ok(move |_, window, cx| {
                on_ok(window, cx);
                true
            })
    });
}

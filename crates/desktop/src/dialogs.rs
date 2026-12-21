//! Dialogs: new deck, new group, import (deck, collection or group),
//! rename/duplicate, and confirmations. Each form is an entity rendered inside a dialog; it does
//! its own (background) work and emits [`FormEvent`] when it's done.

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, px,
};
use mooligan_core::collection::ImportMode;
use mooligan_core::decklist::{ImportReport, ParsedEntry};
use mooligan_core::groups::{ImportFrom, Kind};

use crate::ui;
use crate::user_data::{Revision, UserData, write_in};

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

/// Paste a card list (Arena or MTGO), import it, and show the report.
pub struct ImportForm {
    user: UserData,
    target: ImportTarget,
    name: Entity<InputState>,
    text: Entity<TextareaState>,
    format: Option<&'static str>,
    mode: ImportMode,
    /// Where the cards of a group of owned cards come from.
    from: ImportFrom,
    status: Status,
    created: Option<String>,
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
                "Paste a deck list, e.g.\n\nDeck\n4 Lightning Bolt (M10) 146\n4 Goblin Guide\n\nSideboard\n2 Smash to Smithereens"
            }
            ImportTarget::Collection | ImportTarget::Group { .. } => {
                "Paste a card list, e.g.\n\n4 Lightning Bolt (M10) 146\n1 Goblin Guide *F*"
            }
        };
        let text = cx.new(|cx| TextareaState::new(window, cx).placeholder(example).rows(14));
        Self {
            user,
            target,
            name,
            text,
            format: None,
            mode: ImportMode::Add,
            from: ImportFrom::default(),
            status: Status::Editing,
            created: None,
        }
    }

    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text.read(cx).value().to_string();
        if text.trim().is_empty() {
            return;
        }
        if self.target_is_collection() && self.mode == ImportMode::Replace {
            // Replacing the collection deletes everything not in the list.
            let this = cx.entity().downgrade();
            window.open_alert_dialog(cx, move |alert, _, _| {
                let this = this.clone();
                alert
                    .title("Replace your whole collection?")
                    .description(
                        "Every card that isn't in the pasted list will be removed from your collection.",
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
        let text = self.text.read(cx).value().to_string();
        let name = self.name.read(cx).value().trim().to_string();
        let user = self.user.clone();
        let target = self.target.clone();
        let format = self.format;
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
                match target {
                    ImportTarget::NewDeck => {
                        let name = (!name.is_empty()).then_some(name.as_str());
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
                        .child(div().flex_1().child(Input::new(&self.name)))
                        .child(
                            Button::new("import-format")
                                .outline()
                                .label(ui::format_name(current))
                                .dropdown_caret(true)
                                .dropdown_menu(move |menu, _, _| {
                                    let this = this.clone();
                                    ui::format_menu(
                                        menu,
                                        current,
                                        "No format",
                                        move |key, _, cx| {
                                            let _ = this.update(cx, |this, cx| {
                                                this.format = key;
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
                let label = if self.created.is_some() {
                    "Open deck"
                } else {
                    "Done"
                };
                return v_flex()
                    .gap_3()
                    .child(render_report(report, &what, cx))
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
                        div()
                            .text_sm()
                            .text_color(theme.danger)
                            .child(format!("Import failed: {e}")),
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
        let hint = match &self.target {
            ImportTarget::Deck { name, .. } => {
                format!("The cards of “{name}” will be replaced by this list.")
            }
            _ => "Arena and MTGO formats are both understood; set codes are optional.".into(),
        };
        v_flex()
            .gap_3()
            .children(self.render_options(cx))
            .child(Textarea::new(&self.text).h(px(300.)))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(hint),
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
pub fn render_report(report: &ImportReport, into: &str, cx: &App) -> AnyElement {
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
            .child(
                div()
                    .w(px(56.))
                    .flex_none()
                    .text_color(theme.muted_foreground)
                    .child(format!("Line {n}")),
            )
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
        for e in &report.unresolved {
            body = body.child(line(
                e.line,
                format!("{} {}", e.quantity, e.name),
                "skipped".into(),
            ));
        }
    }
    if !report.errors.is_empty() {
        body = body.child(
            ui::section_title(format!("Unreadable lines ({})", report.errors.len()), cx)
                .text_color(theme.danger)
                .pt_2(),
        );
        for e in &report.errors {
            body = body.child(line(e.line, e.text.clone(), e.message.clone()));
        }
    }
    if !report.short.is_empty() {
        body = body.child(
            ui::section_title(format!("Not enough copies ({})", report.short.len()), cx)
                .text_color(theme.warning)
                .pt_2(),
        );
        for s in &report.short {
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
        for e in &report.inexact {
            body = body.child(line(
                e.entry.line,
                format!("{}{}", e.name, printing(&e.entry)),
                "another printing".into(),
            ));
        }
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

/// The printing a line names, after a space: ` (M10) 146`.
fn printing(line: &ParsedEntry) -> String {
    let set = line.set_code.as_ref().map(|s| s.to_uppercase());
    match (set, &line.collector_number) {
        (Some(set), Some(n)) => format!(" ({set}) {n}"),
        (Some(set), None) => format!(" ({set})"),
        _ => String::new(),
    }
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
        dialog.title(title.clone()).w(px(680.)).child(shown.clone())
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

/// A name and (optionally) a format: new deck, rename, duplicate.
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
                    Button::new("name-form-format")
                        .outline()
                        .small()
                        .label(ui::format_name(current))
                        .dropdown_caret(true)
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
            .child(Input::new(&self.name))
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
            .child(Input::new(&self.name))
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
    let title = title.into();
    let description = description.into();
    let ok = ok.into();
    let on_ok = Rc::new(on_ok);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let on_ok = on_ok.clone();
        alert
            .title(title.clone())
            .description(description.clone())
            .confirm()
            .ok_text(ok.clone())
            .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
            .on_ok(move |_, window, cx| {
                on_ok(window, cx);
                true
            })
    });
}

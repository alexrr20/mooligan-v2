//! Dialogs: new deck, import (deck or collection), rename/duplicate, and
//! confirmations. Each form is an entity rendered inside a dialog; it does
//! its own (background) work and emits [`FormEvent`] when it's done.

use std::cell::Cell;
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
use mooligan_core::decklist::ImportReport;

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
}

enum Status {
    Editing,
    Running,
    Done(Box<ImportReport>),
    Failed(SharedString),
}

/// Paste a deck list (Arena or MTGO), import it, and show the report.
pub struct ImportForm {
    user: UserData,
    target: ImportTarget,
    name: Entity<InputState>,
    text: Entity<TextareaState>,
    format: Option<&'static str>,
    mode: ImportMode,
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
        let text = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(
                    "Paste a deck list, e.g.\n\nDeck\n4 Lightning Bolt (M10) 146\n4 Goblin Guide\n\nSideboard\n2 Smash to Smithereens",
                )
                .rows(14)
        });
        Self {
            user,
            target,
            name,
            text,
            format: None,
            mode: ImportMode::Add,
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
        self.status = Status::Running;
        let changed = match target {
            ImportTarget::Collection => Revision::collection_changed,
            _ => Revision::decks_changed,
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
            ImportTarget::Deck { .. } => None,
            ImportTarget::Collection => {
                let mode = self.mode;
                let this = cx.entity().downgrade();
                Some(
                    h_flex()
                        .gap_3()
                        .items_center()
                        .child(ui::segmented(
                            "import-mode",
                            &["Add to collection", "Replace collection"],
                            usize::from(mode == ImportMode::Replace),
                            move |i, _, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    this.mode = if i == 0 {
                                        ImportMode::Add
                                    } else {
                                        ImportMode::Replace
                                    };
                                    cx.notify();
                                });
                            },
                            cx,
                        ))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(match mode {
                                    ImportMode::Add => "Quantities are added to what you own.",
                                    ImportMode::Replace => {
                                        "Your collection becomes exactly this list."
                                    }
                                }),
                        )
                        .into_any_element(),
                )
            }
        }
    }
}

impl Render for ImportForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        match &self.status {
            Status::Done(report) => {
                let what = match self.target {
                    ImportTarget::Collection => "your collection",
                    _ => "the deck",
                };
                let label = if self.created.is_some() {
                    "Open deck"
                } else {
                    "Done"
                };
                return v_flex()
                    .gap_3()
                    .child(render_report(report, what, cx))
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
            ImportTarget::Collection => "Import",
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
    let problems = report.unresolved.len() + report.errors.len() + report.inexact.len();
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
    if !report.inexact.is_empty() {
        body = body.child(
            ui::section_title(
                format!(
                    "Printing not found, default used ({})",
                    report.inexact.len()
                ),
                cx,
            )
            .text_color(theme.warning)
            .pt_2(),
        );
        for e in &report.inexact {
            let asked = match (&e.entry.set_code, &e.entry.collector_number) {
                (Some(set), Some(n)) => format!(" ({}) {n}", set.to_uppercase()),
                (Some(set), None) => format!(" ({})", set.to_uppercase()),
                _ => String::new(),
            };
            body = body.child(line(
                e.entry.line,
                format!("{}{asked}", e.name),
                "default printing".into(),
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
            let mut state = InputState::new(window, cx).placeholder("Deck name");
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

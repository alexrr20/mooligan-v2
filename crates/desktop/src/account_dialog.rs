//! The account button in the title bar, which leads to the profile, or to
//! signing in while signed out; and the account dialog: signing in
//! with an emailed code, and, once signed in, how syncing goes, the account's
//! devices, exporting its data, signing out and deleting it.

use std::cell::Cell;
use std::time::Duration;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::radio::Radio;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, WindowExt as _,
    h_flex, label::Label, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, FontWeight, Hsla, IntoElement,
    ParentElement as _, Pixels, Render, SharedString, Styled as _, Subscription, Task, Window, div,
    px,
};
use mooligan_core::ids::now_ms;
use mooligan_core::sync::CollectionChoice;
use mooligan_core::sync::account::{Conflict, Link};
use mooligan_core::sync::protocol::{CODE_LENGTH, Device};

use crate::dialogs;
use crate::preferences;
use crate::sync::{AccountEvent, AccountSync, Failure, FailureKind, Health, PendingSignIn};
use crate::ui;
use crate::user_data::run_in;

/// How often "2 minutes ago" is brought up to date.
const CLOCK: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------------------
// The button

/// The title bar's account button, or nothing if there's no account and no
/// server to get one from. Signed in it's the way to the profile
/// (`show_profile`), `selected` while that shows; otherwise to signing in.
pub fn button(
    account: &Entity<AccountSync>,
    selected: bool,
    show_profile: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> Option<AnyElement> {
    let state = account.read(cx);
    if !state.is_available() {
        return None;
    }
    let theme = cx.theme();
    let signed_in = state.link().is_some();
    let (status, dot) = status(state, cx);
    let (name, color) = if signed_in {
        ("Profile", theme.foreground)
    } else {
        ("Account", theme.muted_foreground)
    };
    let account = account.clone();
    let button = Button::new("account")
        .ghost()
        .small()
        .selected(selected)
        .icon(Icon::new(AssetIcon::CircleUser).text_color(color))
        .accessibility_label(format!("{name}. {status}"))
        .tooltip(status)
        .on_click(move |_, window, cx| {
            if signed_in {
                show_profile(window, cx);
            } else {
                open(&account, window, cx);
            }
        });
    Some(dotted(button, dot, px(1.), cx))
}

/// The profile's button for the dialog: syncing, devices, signing out.
pub fn settings_button(account: &Entity<AccountSync>, cx: &App) -> AnyElement {
    let (status, dot) = status(account.read(cx), cx);
    let account = account.clone();
    let button = Button::new("profile-account")
        .outline()
        .small()
        .label("Account…")
        .tooltip(status)
        .on_click(move |_, window, cx| open(&account, window, cx));
    // On the corner, clear of the label.
    dotted(button, dot, px(-3.), cx)
}

/// How the account is doing, and the color of a dot to notice it by.
fn status(state: &AccountSync, cx: &App) -> (SharedString, Option<Hsla>) {
    let theme = cx.theme();
    match (state.link(), state.health()) {
        (None, _) if state.expired().is_some() => (
            "Signed out by the server: sign in again to sync".into(),
            Some(theme.warning),
        ),
        (None, _) => ("Sign in".into(), None),
        (Some(_), _) if state.syncing().is_some() => ("Syncing…".into(), None),
        (Some(_), Health::Offline) => (
            "Offline. Your changes sync when you're back online.".into(),
            Some(theme.muted_foreground),
        ),
        (Some(_), Health::Failing(e) | Health::Stopped(e)) => {
            (format!("Not syncing: {e}").into(), Some(theme.warning))
        }
        (Some(link), Health::Fine) => (synced(link).into(), None),
    }
}

/// `button` with the dot, `inset` from its top right corner.
fn dotted(button: Button, dot: Option<Hsla>, inset: Pixels, cx: &App) -> AnyElement {
    div()
        .relative()
        .flex_none()
        .child(button)
        .children(dot.map(|color| {
            div()
                .absolute()
                .top(inset)
                .right(inset)
                .size(px(8.))
                .rounded_full()
                .border_1()
                .border_color(cx.theme().background)
                .bg(color)
        }))
        .into_any_element()
}

/// Open the account dialog.
pub fn open(account: &Entity<AccountSync>, window: &mut Window, cx: &mut App) {
    let dialog = cx.new(|cx| AccountDialog::new(account.clone(), window, cx));
    let focus = Cell::new(true);
    window.open_dialog(cx, move |shell, window, cx| {
        if focus.replace(false) {
            dialog.update(cx, |dialog, cx| dialog.focus(window, cx));
        }
        shell
            .title("Account")
            .w(px(460.))
            // Coming back from the mail app with a click next to the dialog
            // shouldn't throw the sign-in away.
            .overlay_closable(false)
            // Enter in a field submits it and doesn't close the dialog.
            .on_ok(|_, _, _| false)
            .child(dialog.clone())
    });
}

// ---------------------------------------------------------------------------
// The dialog

enum Step {
    Email,
    /// A code was sent to this address.
    Code {
        email: String,
    },
    /// Both sides have a collection.
    Choose {
        pending: Option<PendingSignIn>,
        conflict: Conflict,
        choice: Option<CollectionChoice>,
    },
    /// The database is being linked. Too late to cancel.
    Linking,
    SignedIn,
    /// Making sure the account should be deleted.
    Delete,
}

enum Devices {
    Loading,
    Loaded(Vec<Device>),
    Failed(SharedString),
}

pub struct AccountDialog {
    account: Entity<AccountSync>,
    step: Step,
    email: Entity<InputState>,
    code: Entity<InputState>,
    /// The request being waited for. Replacing or dropping it ignores the
    /// answer.
    request: Option<Task<()>>,
    error: Option<SharedString>,
    /// Good news about the code, e.g. that another one was sent.
    note: Option<SharedString>,
    devices: Devices,
    device_task: Option<Task<()>>,
    device_error: Option<SharedString>,
    /// Asking where to save the account's data, or saving it.
    export: Option<Task<()>>,
    /// How the last export went.
    exported: Option<Result<SharedString, SharedString>>,
    _clock: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl AccountDialog {
    fn new(account: Entity<AccountSync>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = account.read(cx);
        let signed_in = state.link().is_some();
        let known_email = state.expired().map(|l| l.email.clone());
        let email = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("you@example.com");
            if let Some(email) = known_email {
                input.set_value(email, window, cx);
            }
            input
        });
        let code = cx.new(|cx| InputState::new(window, cx).placeholder("123456"));
        let subscriptions = vec![
            cx.subscribe_in(&email, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.send_code(window, cx),
                InputEvent::Change => this.clear_messages(cx),
                _ => {}
            }),
            cx.subscribe_in(&code, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.submit_code(window, cx),
                InputEvent::Change => this.clear_messages(cx),
                _ => {}
            }),
            cx.observe_in(&account, window, Self::account_changed),
            cx.subscribe_in(&account, window, |this, _, event, window, cx| match event {
                AccountEvent::SignInFailed(e) => {
                    if matches!(this.step, Step::Linking) {
                        this.restart(Some(e.clone()), window, cx);
                    }
                }
                AccountEvent::DeleteFailed(e) => {
                    if matches!(this.step, Step::Delete) {
                        this.error = Some(e.clone());
                        cx.notify();
                    }
                }
                AccountEvent::Synced => {}
            }),
        ];
        let clock = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CLOCK).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        let mut this = Self {
            account,
            step: Step::Email,
            email,
            code,
            request: None,
            error: None,
            note: None,
            devices: Devices::Loading,
            device_task: None,
            device_error: None,
            export: None,
            exported: None,
            _clock: clock,
            _subscriptions: subscriptions,
        };
        if signed_in {
            this.show_account(window, cx);
        }
        this
    }

    fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.step {
            Step::Email => self.email.update(cx, |i, cx| i.focus(window, cx)),
            Step::Code { .. } => self.code.update(cx, |i, cx| i.focus(window, cx)),
            _ => {}
        }
    }

    fn busy(&self) -> bool {
        self.request.is_some()
    }

    fn clear_messages(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        self.note = None;
        cx.notify();
    }

    /// Follow the account: signed in (here or by another program), or signed
    /// out.
    fn account_changed(
        &mut self,
        account: Entity<AccountSync>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let signed_in = account.read(cx).link().is_some();
        let showing_account = matches!(self.step, Step::SignedIn | Step::Delete);
        match self.step {
            // A token that's waiting for a choice is given up here, too.
            _ if signed_in && !showing_account => self.show_account(window, cx),
            Step::SignedIn | Step::Delete if !signed_in => {
                if let Some(link) = account.read(cx).expired() {
                    let email = link.email.clone();
                    self.email
                        .update(cx, |i, cx| i.set_value(email, window, cx));
                }
                self.restart(None, window, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    fn show_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.step = Step::SignedIn;
        self.request = None;
        self.error = None;
        self.note = None;
        self.device_error = None;
        self.devices = Devices::Loading;
        let backend = self.account.read(cx).backend();
        self.device_task = Some(run_in(
            window,
            cx,
            move || backend.devices(),
            |this, result, _, cx| {
                this.device_task = None;
                this.devices = match result {
                    Ok(devices) => Devices::Loaded(devices),
                    Err(e) => {
                        this.check_expired(&e, cx);
                        Devices::Failed(e.message)
                    }
                };
                cx.notify();
            },
        ));
        cx.notify();
    }

    /// Start over at the email address.
    fn restart(
        &mut self,
        error: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step = Step::Email;
        self.request = None;
        self.device_task = None;
        self.export = None;
        self.exported = None;
        self.error = error;
        self.note = None;
        self.code.update(cx, |i, cx| i.set_value("", window, cx));
        self.focus(window, cx);
        cx.notify();
    }

    /// The server signed this device out: a sync settles that.
    fn check_expired(&self, e: &Failure, cx: &mut Context<Self>) {
        if e.kind == FailureKind::Expired {
            self.account.update(cx, |account, cx| account.sync_now(cx));
        }
    }

    /// Email a code to the address in the field, or the same one again.
    fn send_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (email, again) = match &self.step {
            Step::Email => (self.email.read(cx).value().trim().to_string(), false),
            Step::Code { email } => (email.clone(), true),
            _ => return,
        };
        if self.busy() || email.is_empty() {
            return;
        }
        let Some(server) = self.account.read(cx).server().map(str::to_string) else {
            return;
        };
        self.clear_messages(cx);
        let backend = self.account.read(cx).backend();
        let to = email.clone();
        self.request = Some(run_in(
            window,
            cx,
            move || backend.request_code(&server, &to),
            move |this, result, window, cx| {
                this.request = None;
                match result {
                    Ok(()) => {
                        if again {
                            this.note = Some("Another code is on its way.".into());
                        }
                        this.step = Step::Code { email };
                        this.focus(window, cx);
                    }
                    Err(e) => this.error = Some(e.message),
                }
                cx.notify();
            },
        ));
    }

    fn submit_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Step::Code { email } = &self.step else {
            return;
        };
        if self.busy() {
            return;
        }
        let code = digits(&self.code.read(cx).value());
        if code.len() != CODE_LENGTH {
            self.error = Some(format!("The code has {CODE_LENGTH} digits").into());
            cx.notify();
            return;
        }
        let email = email.clone();
        let Some(server) = self.account.read(cx).server().map(str::to_string) else {
            return;
        };
        self.clear_messages(cx);
        let backend = self.account.read(cx).backend();
        let executor = cx.background_executor().clone();
        self.request = Some(run_in(
            window,
            cx,
            move || backend.verify_code(&server, &email, &code, executor),
            |this, result, _, cx| {
                this.request = None;
                match result {
                    Ok(pending) => match pending.conflict {
                        Some(conflict) => {
                            this.step = Step::Choose {
                                pending: Some(pending),
                                conflict,
                                choice: None,
                            }
                        }
                        // Nothing to combine, so it doesn't matter.
                        None => this.link(pending, CollectionChoice::Combine, cx),
                    },
                    Err(e) => this.error = Some(e.message),
                }
                cx.notify();
            },
        ));
    }

    fn link(&mut self, pending: PendingSignIn, choice: CollectionChoice, cx: &mut Context<Self>) {
        self.step = Step::Linking;
        self.account
            .update(cx, |account, cx| account.sign_in(pending, choice, cx));
        cx.notify();
    }

    fn choose(&mut self, choice: CollectionChoice, cx: &mut Context<Self>) {
        if let Step::Choose { choice: chosen, .. } = &mut self.step {
            *chosen = Some(choice);
            cx.notify();
        }
    }

    fn confirm_choice(&mut self, cx: &mut Context<Self>) {
        if let Step::Choose {
            pending,
            choice: Some(choice),
            ..
        } = &mut self.step
        {
            let choice = *choice;
            if let Some(pending) = pending.take() {
                self.link(pending, choice, cx);
            }
        }
    }

    fn remove_device(&mut self, device: &Device, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let id = device.id.clone();
        dialogs::confirm(
            format!("Sign out “{}”?", device.name),
            "It keeps its decks and collection, but stops syncing until someone signs in on it \
             again.",
            "Sign out",
            window,
            cx,
            move |window, cx| {
                let _ = this.update(cx, |this, cx| this.remove(id.clone(), window, cx));
            },
        );
    }

    fn remove(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let backend = self.account.read(cx).backend();
        self.device_error = None;
        let removed = id.clone();
        self.device_task = Some(run_in(
            window,
            cx,
            move || backend.remove_device(&removed),
            move |this, result, _, cx| {
                this.device_task = None;
                match result {
                    Ok(()) => {
                        if let Devices::Loaded(devices) = &mut this.devices {
                            devices.retain(|d| d.id != id);
                        }
                    }
                    Err(e) => {
                        this.check_expired(&e, cx);
                        this.device_error = Some(e.message);
                    }
                }
                cx.notify();
            },
        ));
        cx.notify();
    }

    /// Ask where to save the account's data, then fetch and save it.
    fn export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.export.is_some() {
            return;
        }
        self.exported = None;
        let backend = self.account.read(cx).backend();
        let dir = std::env::home_dir().unwrap_or_default();
        let chosen = cx.prompt_for_new_path(&dir, Some("mooligan-account.json"));
        self.export = Some(cx.spawn_in(window, async move |this, cx| {
            let path = match chosen.await {
                Ok(Ok(Some(path))) => path,
                result => {
                    let _ = this.update(cx, |this, cx| {
                        this.export = None;
                        if let Ok(Err(e)) = result {
                            this.exported = Some(Err(format!("Couldn't ask where: {e}").into()));
                        }
                        cx.notify();
                    });
                    return;
                }
            };
            let name = path
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            let work = cx
                .background_executor()
                .spawn(async move { backend.export(&path) });
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.export = None;
                this.exported = Some(match result {
                    Ok(()) => Ok(format!("Your account data is saved as {name}.").into()),
                    Err(e) => {
                        this.check_expired(&e, cx);
                        Err(e.message)
                    }
                });
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Ask before deleting the account.
    fn confirm_delete(&mut self, cx: &mut Context<Self>) {
        self.step = Step::Delete;
        self.error = None;
        cx.notify();
    }

    fn cancel_delete(&mut self, cx: &mut Context<Self>) {
        if self.account.read(cx).deleting() {
            return;
        }
        self.step = Step::SignedIn;
        self.error = None;
        cx.notify();
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        self.account
            .update(cx, |account, cx| account.delete_account(cx));
        cx.notify();
    }

    // Rendering.

    fn render_messages(&self, cx: &App) -> Option<Label> {
        let theme = cx.theme();
        let (text, color) = match (&self.error, &self.note) {
            (Some(error), _) => (error, theme.danger),
            (None, Some(note)) => (note, theme.muted_foreground),
            (None, None) => return None,
        };
        Some(Label::new(text.clone()).text_sm().text_color(color))
    }

    fn render_exported(&self, cx: &App) -> Option<Label> {
        let theme = cx.theme();
        let (text, color) = match self.exported.as_ref()? {
            Ok(note) => (note, theme.muted_foreground),
            Err(error) => (error, theme.danger),
        };
        Some(Label::new(text.clone()).text_sm().text_color(color))
    }

    fn export_button(&self, id: &'static str, cx: &mut Context<Self>) -> Button {
        Button::new(id)
            .outline()
            .small()
            .label("Export account data…")
            .loading(self.export.is_some())
            .on_click(cx.listener(|this, _, window, cx| this.export(window, cx)))
    }

    fn render_email(&self, cx: &mut Context<Self>) -> AnyElement {
        let expired = self.account.read(cx).expired().is_some();
        let intro = if expired {
            "This device was signed out of your account. Sign in again to keep syncing; \
             your decks and collection are still here."
        } else {
            "Sign in to sync your decks and collection between computers. Mooligan works \
             without an account, too."
        };
        let empty = self.email.read(cx).value().trim().is_empty();
        v_flex()
            .gap_3()
            .child(muted(intro, cx))
            .child(ui::text_box(&self.email).disabled(self.busy()))
            .children(self.render_messages(cx))
            .child(
                DialogFooter::new().child(cancel()).child(
                    Button::new("account-send-code")
                        .primary()
                        .label("Send code")
                        .loading(self.busy())
                        .disabled(empty)
                        .on_click(cx.listener(|this, _, window, cx| this.send_code(window, cx))),
                ),
            )
            .into_any_element()
    }

    fn render_code(&self, email: &str, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy();
        v_flex()
            .gap_3()
            .child(muted(
                format!("Enter the {CODE_LENGTH}-digit code we sent to {email}."),
                cx,
            ))
            .child(ui::text_box(&self.code).disabled(busy))
            .children(self.render_messages(cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("account-resend")
                            .ghost()
                            .small()
                            .label("Send another code")
                            .disabled(busy)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.send_code(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("account-change-email")
                            .ghost()
                            .small()
                            .label("Use another email")
                            .disabled(busy)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.restart(None, window, cx)),
                            ),
                    ),
            )
            .child(
                DialogFooter::new().child(cancel()).child(
                    Button::new("account-verify")
                        .primary()
                        .label("Sign in")
                        .loading(busy)
                        .on_click(cx.listener(|this, _, window, cx| this.submit_code(window, cx))),
                ),
            )
            .into_any_element()
    }

    fn render_choice(
        &self,
        conflict: Conflict,
        choice: Option<CollectionChoice>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cards = |n: u64| {
            let noun = if n == 1 { "card" } else { "cards" };
            format!("{} {noun}", ui::count(n))
        };
        let options = [
            (
                "account-combine",
                CollectionChoice::Combine,
                "Combine",
                "Add this device's quantities to the account's. If it's the same collection on \
                 both sides, every card ends up doubled.",
            ),
            (
                "account-use-account",
                CollectionChoice::UseAccount,
                "Use the account's collection",
                "Replace the collection on this device with the account's.",
            ),
        ];
        let theme = cx.theme().clone();
        let outline = preferences::outline(cx);
        v_flex()
            .gap_3()
            .child(muted(
                format!(
                    "Both this device and your account have a collection: {} here, {} in the \
                     account. What should happen to them?",
                    cards(conflict.local_copies),
                    cards(conflict.account_copies)
                ),
                cx,
            ))
            .children(options.map(|(id, option, label, text)| {
                let chosen = choice == Some(option);
                Radio::new(id)
                    .label(label)
                    .checked(chosen)
                    .w_full()
                    .p_3()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(if chosen { outline } else { theme.border })
                    .child(
                        fine_print(text, cx)
                            .id(SharedString::from(text))
                            .line_height(px(17.)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.choose(option, cx)))
            }))
            .child(muted(
                "Decks are kept from both sides. This device's data is backed up first.",
                cx,
            ))
            .child(
                DialogFooter::new().child(cancel()).child(
                    Button::new("account-choose")
                        .primary()
                        .label("Continue")
                        .disabled(choice.is_none())
                        .on_click(cx.listener(|this, _, _, cx| this.confirm_choice(cx))),
                ),
            )
            .into_any_element()
    }

    fn render_account(&self, link: &Link, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let state = self.account.read(cx);
        let syncing = state.syncing();
        let (status, color) = match (syncing, state.health()) {
            (Some(p), _) => {
                let mut text = match link.last_synced_at {
                    None => "First sync…".to_string(),
                    Some(_) => "Syncing…".to_string(),
                };
                if p.received > 0 {
                    text.push_str(&format!(" {} received", ui::count(p.received as u64)));
                }
                if p.sent > 0 {
                    let comma = if p.received > 0 { "," } else { "" };
                    text.push_str(&format!("{comma} {} sent", ui::count(p.sent as u64)));
                }
                (text, theme.muted_foreground)
            }
            (None, Health::Fine) => (synced(link), theme.muted_foreground),
            (None, Health::Offline) => (
                format!("Offline, will retry. {}", synced(link)),
                theme.muted_foreground,
            ),
            (None, Health::Failing(e)) => (format!("{e}. Will retry."), theme.danger),
            (None, Health::Stopped(e)) => (format!("{e}."), theme.danger),
        };
        let backup = state.backup().map(|path| {
            let name = path
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            fine_print(
                format!(
                    "What was on this device before signing in is saved as {name}, next to your \
                     user database."
                ),
                cx,
            )
        });
        v_flex()
            .gap_4()
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                Label::new(link.email.clone())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate(),
                            )
                            .child(Label::new(status).text_sm().text_color(color)),
                    )
                    .child(
                        Button::new("account-sync")
                            .outline()
                            .small()
                            .label("Sync now")
                            .loading(syncing.is_some())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.account.update(cx, |account, cx| account.sync_now(cx))
                            })),
                    ),
            )
            .children(backup)
            .child(self.render_devices(cx))
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .child(
                                fine_print(
                                    "A copy of everything the server keeps for your account.",
                                    cx,
                                )
                                .flex_1()
                                .min_w_0(),
                            )
                            .child(self.export_button("account-export", cx)),
                    )
                    .children(self.render_exported(cx)),
            )
            .child(
                h_flex()
                    .pt_3()
                    .gap_3()
                    .items_center()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        fine_print(
                            "Signing out keeps your decks and collection on this computer.",
                            cx,
                        )
                        .flex_1()
                        .min_w_0(),
                    )
                    .child(
                        Button::new("account-delete")
                            .ghost()
                            .small()
                            .label("Delete account…")
                            .on_click(cx.listener(|this, _, _, cx| this.confirm_delete(cx))),
                    )
                    .child(
                        Button::new("account-sign-out")
                            .outline()
                            .small()
                            .label("Sign out")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.account.update(cx, |account, cx| account.sign_out(cx))
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_delete(&self, link: &Link, cx: &mut Context<Self>) -> AnyElement {
        let deleting = self.account.read(cx).deleting();
        v_flex()
            .gap_3()
            .child(Label::new("Delete your account?").font_weight(FontWeight::SEMIBOLD))
            .child(muted(
                format!(
                    "This deletes the account {} and everything the server keeps for it. Every \
                     device is signed out of it.",
                    link.email
                ),
                cx,
            ))
            .child(muted(
                "Your decks and collection stay on this computer and on your others. This can't \
                 be undone.",
                cx,
            ))
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(
                        fine_print("You can save a copy of your account data first.", cx)
                            .flex_1()
                            .min_w_0(),
                    )
                    .child(self.export_button("account-delete-export", cx)),
            )
            .children(self.render_exported(cx))
            .children(self.render_messages(cx))
            .child(
                DialogFooter::new()
                    .child(
                        Button::new("account-delete-cancel")
                            .label("Cancel")
                            .disabled(deleting)
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_delete(cx))),
                    )
                    .child(
                        Button::new("account-delete-confirm")
                            .danger()
                            .label("Delete account")
                            .loading(deleting)
                            .disabled(deleting)
                            .on_click(cx.listener(|this, _, _, cx| this.delete(cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_devices(&self, cx: &mut Context<Self>) -> AnyElement {
        let rows: Vec<AnyElement> = match &self.devices {
            Devices::Loading => vec![muted("Loading…", cx).into_any_element()],
            Devices::Failed(e) => {
                vec![muted(format!("Couldn't load them: {e}"), cx).into_any_element()]
            }
            Devices::Loaded(devices) => devices
                .iter()
                .enumerate()
                .map(|(i, device)| self.render_device(i, device, cx))
                .collect(),
        };
        let theme = cx.theme();
        v_flex()
            .gap_2()
            .child(ui::section_title("Devices", cx))
            .children(rows)
            .children(
                self.device_error
                    .clone()
                    .map(|e| Label::new(e).text_sm().text_color(theme.danger)),
            )
            .into_any_element()
    }

    fn render_device(&self, index: usize, device: &Device, cx: &mut Context<Self>) -> AnyElement {
        let note = if device.current {
            "This device".to_string()
        } else {
            format!("Last used {}", ago(device.last_used_at, now_ms()))
        };
        let removing = self.device_task.is_some();
        let target = device.clone();
        h_flex()
            .gap_3()
            .min_h(px(34.))
            .items_center()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        Label::new(device.name.clone())
                            .id(("device-name", index))
                            .text_sm()
                            .truncate(),
                    )
                    .child(fine_print(note, cx).id(("device-note", index))),
            )
            .when(!device.current, |row| {
                row.child(
                    Button::new(ElementId::Name(format!("device-{}", device.id).into()))
                        .ghost()
                        .small()
                        .label("Sign out")
                        .disabled(removing)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.remove_device(&target, window, cx)
                        })),
                )
            })
            .into_any_element()
    }
}

impl Render for AccountDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.step {
            Step::Email => self.render_email(cx),
            Step::Code { email } => self.render_code(&email.clone(), cx),
            Step::Choose {
                conflict, choice, ..
            } => self.render_choice(*conflict, *choice, cx),
            Step::Linking => muted("Signing in…", cx).into_any_element(),
            Step::SignedIn => match self.account.read(cx).link().cloned() {
                Some(link) => self.render_account(&link, cx),
                None => div().into_any_element(),
            },
            Step::Delete => match self.account.read(cx).link().cloned() {
                Some(link) => self.render_delete(&link, cx),
                None => div().into_any_element(),
            },
        }
    }
}

/// Labels are told apart by where they're made, hence `track_caller`.
#[track_caller]
fn muted(text: impl Into<SharedString>, cx: &App) -> Label {
    Label::new(text)
        .text_sm()
        .text_color(cx.theme().muted_foreground)
}

/// Like [`muted`], smaller.
#[track_caller]
fn fine_print(text: impl Into<SharedString>, cx: &App) -> Label {
    Label::new(text)
        .text_xs()
        .text_color(cx.theme().muted_foreground)
}

/// Closing the dialog drops it, which gives up a token it was holding.
fn cancel() -> Button {
    Button::new("account-cancel")
        .label("Cancel")
        .on_click(|_, window, cx| window.close_dialog(cx))
}

/// The digits of a pasted code, whatever was around them.
fn digits(code: &str) -> String {
    code.chars().filter(char::is_ascii_digit).collect()
}

fn synced(link: &Link) -> String {
    match link.last_synced_at {
        Some(at) => format!("Last synced {}", ago(at, now_ms())),
        None => "Not synced yet".to_string(),
    }
}

/// How long before `now` something was, both in Unix ms.
pub(crate) fn ago(then: i64, now: i64) -> String {
    let minutes = (now - then).max(0) / 60_000;
    let of = |n: i64, unit: &str| {
        let s = if n == 1 { "" } else { "s" };
        format!("{n} {unit}{s} ago")
    };
    match minutes {
        0 => "just now".to_string(),
        1..60 => of(minutes, "minute"),
        60..1440 => of(minutes / 60, "hour"),
        _ => of(minutes / 1440, "day"),
    }
}

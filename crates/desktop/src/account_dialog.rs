//! The account button and the signed-in account settings dialog. While
//! signed out the same button opens the full-window sign-in page.

use std::time::Duration;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogFooter, DialogId};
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
use scrollrack_core::ids::now_ms;
use scrollrack_core::sync::account::Link;
use scrollrack_core::sync::protocol::Device;

use crate::dialogs;
use crate::sign_in;
use crate::sync::{AccountEvent, AccountSync, Failure, FailureKind, Health};
use crate::ui::{self, DialogPresentation as _};
use crate::updates;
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
        (Some(_), Health::Outdated) => (updates::too_old(cx).0, Some(theme.warning)),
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

/// Open account settings, or request the sign-in page if signed out.
pub fn open(account: &Entity<AccountSync>, window: &mut Window, cx: &mut App) {
    if account.read(cx).link().is_none() {
        if account.read(cx).server().is_some() {
            account.update(cx, |_, cx| cx.emit(sign_in::Requested));
        }
        return;
    }
    let dialog = cx.new(|cx| AccountDialog::new(account.clone(), window, cx));
    let view = dialog.clone();
    let id = window.open_dialog(cx, move |shell, _, _| {
        shell
            .presented()
            .title("Account")
            .w(px(460.))
            .overlay_closable(false)
            .on_ok(|_, _, _| false)
            .child(view.clone())
    });
    dialog.update(cx, |dialog, _| dialog.id = Some(id));
}

enum Step {
    SignedIn,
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
    id: Option<DialogId>,
    error: Option<SharedString>,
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
        let subscriptions = vec![
            cx.observe_in(&account, window, |this, account, window, cx| {
                if account.read(cx).link().is_none()
                    && let Some(id) = this.id.take()
                {
                    window.close_dialog_by_id(id, cx);
                    open(&account, window, cx);
                }
                cx.notify();
            }),
            cx.subscribe(&account, |this, _, event, cx| {
                if let AccountEvent::DeleteFailed(error) = event
                    && matches!(this.step, Step::Delete)
                {
                    this.error = Some(error.clone());
                    cx.notify();
                }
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
            step: Step::SignedIn,
            id: None,
            error: None,
            devices: Devices::Loading,
            device_task: None,
            device_error: None,
            export: None,
            exported: None,
            _clock: clock,
            _subscriptions: subscriptions,
        };
        this.load_devices(window, cx);
        this
    }

    fn load_devices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    /// The server signed this device out: a sync settles that.
    fn check_expired(&self, e: &Failure, cx: &mut Context<Self>) {
        if e.kind == FailureKind::Expired {
            self.account.update(cx, |account, cx| account.sync_now(cx));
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
        let chosen = cx.prompt_for_new_path(&dir, Some("scrollrack-account.json"));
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

    fn render_account(&self, link: &Link, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let state = self.account.read(cx);
        let syncing = state.syncing();
        let mut update = None;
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
            (None, Health::Outdated) => {
                let (text, action) = updates::too_old(cx);
                update = action;
                (text.into(), theme.danger)
            }
        };
        let update = update.map(|action| {
            Button::new("account-update")
                .outline()
                .small()
                .label(action.label())
                .on_click(move |_, window, cx| action.run(window, cx))
        });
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
            .children(update.map(|button| h_flex().child(button)))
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
            .children(
                self.error
                    .clone()
                    .map(|error| Label::new(error).text_sm().text_color(cx.theme().danger)),
            )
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
        let Some(link) = self.account.read(cx).link().cloned() else {
            return div().into_any_element();
        };
        match self.step {
            Step::SignedIn => self.render_account(&link, cx),
            Step::Delete => self.render_delete(&link, cx),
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

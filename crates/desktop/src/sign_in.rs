//! Passwordless sign-in. Dropping this page cancels outstanding requests and
//! gives up any token still waiting on a collection choice. An account without
//! a username, as every new one, is asked for it last, and this page comes back
//! for it until there's one.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::radio::Radio;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, TitleBar, h_flex, label::Label, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, DismissEvent, Easing, Entity, EventEmitter,
    FocusHandle, Focusable as _, FontWeight, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, TimedTransformation, Transformation, Window, div, linear_color_stop,
    linear_gradient, point, px, radians, rgb, size, svg, white,
};
use scrollrack_core::sync::CollectionChoice;
use scrollrack_core::sync::account::{Conflict, Identity, Link};
use scrollrack_core::sync::protocol::CODE_LENGTH;
use scrollrack_core::sync::protocol::validate::normalize_username;

use crate::app::TITLE_BAR_HEIGHT;
use crate::friends::Friends;
use crate::friends_view::{invalid_username, lost, username_rule};
use crate::sync::{AccountEvent, AccountSync, Failure, FailureKind, FriendAction, PendingSignIn};
use crate::ui;
use crate::updates;
use crate::user_data::run_in;

/// The title bar, Friends and the settings dialog all lead here.
pub struct Requested;
impl EventEmitter<Requested> for AccountSync {}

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
    Linking {
        needs_username: bool,
    },
    /// Signed in, as this. The way out is to sign out.
    Username {
        identity: Identity,
    },
}

pub struct SignInPage {
    /// The app focuses this when the active control goes away.
    page_focus: FocusHandle,
    account: Entity<AccountSync>,
    friends: Entity<Friends>,
    step: Step,
    email: Entity<InputState>,
    code: Entity<InputState>,
    username: Entity<InputState>,
    /// The request being waited for. Replacing or dropping it ignores the
    /// answer.
    request: Option<Task<()>>,
    error: Option<SharedString>,
    /// It's that this version of the app is too old.
    outdated: bool,
    /// Good news about the code, e.g. that another one was sent.
    note: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DismissEvent> for SignInPage {}

impl SignInPage {
    /// Signed in already, it's only for the username.
    pub fn new(
        friends: Entity<Friends>,
        page_focus: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let account = friends.read(cx).account().clone();
        let known_email = account.read(cx).expired().map(|l| l.email.clone());
        let email = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("you@example.com");
            if let Some(email) = known_email {
                input.set_value(email, window, cx);
            }
            input
        });
        let code = cx.new(|cx| InputState::new(window, cx).placeholder("123456"));
        let username = cx.new(|cx| InputState::new(window, cx).placeholder("username"));
        let subscriptions = vec![
            cx.subscribe_in(&email, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.send_code(window, cx),
                InputEvent::Change => this.clear_messages(cx),
                InputEvent::Focus | InputEvent::Blur => cx.notify(),
            }),
            cx.subscribe_in(&code, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.submit_code(window, cx),
                InputEvent::Change => this.clear_messages(cx),
                InputEvent::Focus | InputEvent::Blur => cx.notify(),
            }),
            cx.subscribe_in(
                &username,
                window,
                |this, _, event, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.save_username(window, cx),
                    InputEvent::Change => this.clear_messages(cx),
                    InputEvent::Focus | InputEvent::Blur => cx.notify(),
                },
            ),
            cx.observe_in(&account, window, |this, _, window, cx| {
                this.account_changed(window, cx)
            }),
            cx.observe(&friends, |this, friends, cx| {
                // Picked on another device, for example.
                if matches!(this.step, Step::Username { .. })
                    && friends.read(cx).username().is_some()
                {
                    cx.emit(DismissEvent);
                }
            }),
            cx.subscribe_in(&account, window, |this, _, event, window, cx| {
                if let AccountEvent::SignInFailed(error) = event
                    && matches!(this.step, Step::Linking { .. })
                {
                    this.restart(Some(error.clone()), window, cx);
                }
            }),
        ];
        let step = match account.read(cx).link() {
            Some(link) => Step::Username {
                identity: link.identity(),
            },
            None => Step::Email,
        };
        let this = Self {
            page_focus,
            account,
            friends,
            step,
            email,
            code,
            username,
            request: None,
            error: None,
            outdated: false,
            note: None,
            _subscriptions: subscriptions,
        };
        this.focus(window, cx);
        this
    }

    fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.step {
            Step::Email => self.email.update(cx, |i, cx| i.focus(window, cx)),
            Step::Code { .. } => self.code.update(cx, |i, cx| i.focus(window, cx)),
            Step::Username { .. } => self.username.update(cx, |i, cx| i.focus(window, cx)),
            _ => {}
        }
    }

    /// Follow sign-ins and sign-outs, also those made by another program.
    fn account_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = self.account.read(cx).link().map(Link::identity);
        match (&self.step, now) {
            (Step::Username { identity }, now) if now.as_ref() == Some(identity) => {}
            (
                Step::Linking {
                    needs_username: true,
                },
                Some(identity),
            ) => {
                self.step = Step::Username { identity };
                self.focus(window, cx);
                cx.notify();
            }
            // The sign-in the username was for is over.
            (Step::Username { .. }, _) | (_, Some(_)) => cx.emit(DismissEvent),
            (_, None) => {}
        }
    }

    fn busy(&self) -> bool {
        self.request.is_some()
    }

    fn failed(&mut self, failure: Failure, cx: &mut Context<Self>) {
        self.outdated = failure.kind == FailureKind::Outdated;
        if self.outdated {
            updates::set_too_old(true, cx);
        }
        self.error = Some(failure.message);
    }

    fn clear_messages(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        self.outdated = false;
        self.note = None;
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
        self.error = error;
        self.outdated = false;
        self.note = None;
        self.code.update(cx, |i, cx| i.set_value("", window, cx));
        self.focus(window, cx);
        cx.notify();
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
                    Err(e) => this.failed(e, cx),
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
                    Err(e) => this.failed(e, cx),
                }
                cx.notify();
            },
        ));
    }

    fn link(&mut self, pending: PendingSignIn, choice: CollectionChoice, cx: &mut Context<Self>) {
        self.step = Step::Linking {
            needs_username: pending.needs_username,
        };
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

    fn save_username(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() || !matches!(self.step, Step::Username { .. }) {
            return;
        }
        let typed = self.username.read(cx).value();
        if typed.trim().is_empty() {
            return;
        }
        let Some(name) = normalize_username(&typed) else {
            self.error = Some(invalid_username().into());
            cx.notify();
            return;
        };
        self.clear_messages(cx);
        let set = self.friends.update(cx, |friends, cx| {
            friends.act(FriendAction::SetUsername(name), cx)
        });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = set.await;
            let _ = this.update(cx, |this, cx| {
                this.request = None;
                match result {
                    Ok(_) => cx.emit(DismissEvent),
                    // The account says so, and this page closes.
                    Err(e) if lost(&e) => {}
                    Err(e) => this.failed(e, cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn render_field(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        use gpui_kit::component::input::InputContentType;
        let (state, label, icon, kind) = match self.step {
            Step::Email => (
                &self.email,
                "Email address",
                include_bytes!("../assets/sign_in/mail.svg").as_slice(),
                InputContentType::EmailAddress,
            ),
            Step::Username { .. } => (
                &self.username,
                "Username",
                include_bytes!("../assets/icons/profile.svg").as_slice(),
                InputContentType::Username,
            ),
            _ => (
                &self.code,
                "Sign-in code",
                include_bytes!("../assets/icons/lock.svg").as_slice(),
                InputContentType::OneTimeCode,
            ),
        };
        let focused = state.read(cx).focus_handle(cx).is_focused(window);
        let rule = matches!(self.step, Step::Username { .. }) && self.error.is_none();
        let (error, update) = match self.outdated {
            true => {
                let (text, action) = updates::too_old(cx);
                (Some(text), action)
            }
            false => (self.error.clone(), None),
        };
        // The text cursor and selection use the user's theme, even on this page.
        let field = Input::new(state)
            .aria_label(label)
            .content_type(kind)
            .prefix(
                svg()
                    .data(icon)
                    .size(px(17.))
                    .text_color(cx.theme().muted_foreground),
            )
            .appearance(false)
            .disabled(self.busy())
            .bg(rgb(if cx.theme().is_dark() {
                0x191920
            } else {
                0xf1f0fa
            }))
            .border_1()
            .border_color(rgb(if self.error.is_some() {
                0xff9297
            } else if focused {
                0xbbabfa
            } else {
                0x42424d
            }))
            .rounded(px(10.))
            .px(px(15.))
            .gap(px(10.))
            .text_size(px(16.));
        v_flex()
            .gap(px(9.))
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        Label::new(label)
                            .text_color(white())
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .when(matches!(self.step, Step::Code { .. }), |row| {
                        row.child(
                            secondary("account-resend", "Resend code", cx)
                                .h(px(24.))
                                .small()
                                .disabled(self.busy())
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.send_code(window, cx)),
                                ),
                        )
                    }),
            )
            .child(gpui_kit::Styled::h(field, px(48.)))
            .children(error.map(|error| Label::new(error).text_sm().text_color(rgb(0xff9ca6))))
            .when(rule, |field| {
                field.child(Label::new(username_rule()).text_sm().text_color(rgb(MUTED)))
            })
            .children(update.map(|action| {
                h_flex().child(
                    secondary("account-update", action.label(), cx)
                        // Its label lines up with the message.
                        .ml(px(-10.))
                        .on_click(move |_, window, cx| action.run(window, cx)),
                )
            }))
            .children(
                self.note
                    .as_ref()
                    .map(|note| Label::new(note.clone()).text_sm().text_color(rgb(0xc9befd))),
            )
            .into_any_element()
    }

    fn render_email(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let expired = self.account.read(cx).expired().is_some();
        let (title, intro) = if expired {
            (
                "Sign in again",
                "This device was signed out of your account. Your decks and collection are still here.",
            )
        } else {
            ("Sign in", "Sync your decks and collection across devices.")
        };
        let empty = self.email.read(cx).value().trim().is_empty();
        v_flex()
            .gap(px(16.))
            .child(heading(title, intro))
            .child(self.render_field(window, cx))
            .child(
                primary(
                    "account-send-code",
                    "Send sign-in code",
                    empty,
                    self.busy(),
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.send_code(window, cx))),
            )
            .child(self.cancel("Continue without an account", cx).w_full())
            .into_any_element()
    }

    fn render_code(&self, email: &str, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy();
        v_flex()
            .gap(px(16.))
            .child(heading(
                "Check your email",
                format!("Enter the {CODE_LENGTH}-digit code we sent to {email}."),
            ))
            .child(self.render_field(window, cx))
            .child(
                primary("account-verify", "Sign in", false, busy, cx)
                    .on_click(cx.listener(|this, _, window, cx| this.submit_code(window, cx))),
            )
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        secondary("account-change-email", "Change email", cx)
                            .disabled(busy)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.restart(None, window, cx)),
                            ),
                    )
                    .child(self.cancel("Cancel", cx)),
            )
            .into_any_element()
    }

    fn render_username(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let empty = self.username.read(cx).value().trim().is_empty();
        v_flex()
            .gap(px(16.))
            .child(heading(
                "Pick a username",
                "It's how friends find you. Your email address stays private.",
            ))
            .child(self.render_field(window, cx))
            .child(
                primary("account-username", "Continue", empty, self.busy(), cx)
                    .on_click(cx.listener(|this, _, window, cx| this.save_username(window, cx))),
            )
            .child(
                secondary("account-leave", "Sign out", cx)
                    .w_full()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.account.update(cx, |account, cx| account.sign_out(cx))
                    })),
            )
            .into_any_element()
    }

    fn cancel(&self, label: &'static str, cx: &mut Context<Self>) -> Button {
        secondary("account-cancel", label, cx)
            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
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
        v_flex()
            .gap(px(10.))
            .child(
                Label::new("Sync your collection")
                    .text_color(white())
                    .text_size(px(30.))
                    .line_height(px(36.))
                    .font_weight(FontWeight::BOLD),
            )
            .child(description(format!(
                "You have {} here, {} in the account. Which collection should you keep?",
                cards(conflict.local_copies),
                cards(conflict.account_copies)
            )))
            .children(options.map(|(id, option, label, text)| {
                let chosen = choice == Some(option);
                Radio::new(id)
                    .label(label)
                    .checked(chosen)
                    .w_full()
                    .px_3()
                    .py(px(9.))
                    .rounded(px(10.))
                    .bg(rgb(if chosen { 0x272339 } else { 0x191920 }))
                    .text_color(white())
                    .border_1()
                    .border_color(rgb(if chosen { 0xbbabfa } else { 0x42424d }))
                    .child(Label::new(text).text_sm().text_color(rgb(MUTED)))
                    .on_click(cx.listener(move |this, _, _, cx| this.choose(option, cx)))
            }))
            .child(
                Label::new("We keep both sets of decks. Your local data is backed up first.")
                    .text_sm()
                    .text_color(rgb(MUTED)),
            )
            .child(
                primary("account-choose", "Continue", choice.is_none(), false, cx)
                    .on_click(cx.listener(|this, _, _, cx| this.confirm_choice(cx))),
            )
            .child(self.cancel("Cancel", cx).w_full())
            .into_any_element()
    }
}

const MUTED: u32 = 0xb3b2c1;
const BACKGROUND: u32 = 0x0b0b11;

fn description(text: impl Into<SharedString>) -> impl IntoElement {
    Label::new(text)
        .text_size(px(16.))
        .line_height(px(23.))
        .text_color(rgb(MUTED))
}

fn heading(title: &'static str, text: impl Into<SharedString>) -> impl IntoElement {
    v_flex()
        .gap(px(8.))
        .pb(px(10.))
        .child(
            Label::new(title)
                .text_color(white())
                .text_size(px(40.))
                .line_height(px(48.))
                .font_weight(FontWeight::BOLD),
        )
        .child(description(text))
}

fn primary(id: &'static str, label: &'static str, disabled: bool, busy: bool, cx: &App) -> Button {
    let ink = rgb(BACKGROUND).into();
    Button::new(id)
        .custom(
            ButtonCustomVariant::new(cx)
                .foreground(ink)
                .hover(rgb(0xebe6ff).into())
                .active(rgb(0xc5b7f9).into()),
        )
        .large()
        .w_full()
        .h(px(48.))
        .rounded(px(10.))
        .text_color(ink)
        .bg(rgb(if disabled { 0xbcb2e0 } else { 0xdaceff }))
        .font_weight(FontWeight::SEMIBOLD)
        .label(label)
        .when(!busy, |button| {
            button.child(Icon::new(IconName::ArrowRight).size(px(17.)))
        })
        .disabled(disabled)
        .loading(busy)
}

fn secondary(id: &'static str, label: &'static str, cx: &App) -> Button {
    Button::new(id)
        .custom(
            ButtonCustomVariant::new(cx)
                .foreground(rgb(0xbdbbc9).into())
                .hover_foreground(white())
                .hover(white().opacity(0.06))
                .active(white().opacity(0.10)),
        )
        .h(px(34.))
        .rounded(px(8.))
        .label(label)
}

impl Render for SignInPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width);
        let height = f32::from(viewport.height);
        let choosing = matches!(self.step, Step::Choose { .. });
        let compact = height < 600. || choosing;
        let wide = width >= 900.;
        let body = match &self.step {
            Step::Email => self.render_email(window, cx),
            Step::Code { email } => self.render_code(email, window, cx),
            Step::Choose {
                conflict, choice, ..
            } => self.render_choice(*conflict, *choice, cx),
            Step::Username { .. } => self.render_username(window, cx),
            Step::Linking { .. } => {
                heading("Signing in…", "Syncing your decks and collection.").into_any_element()
            }
        };
        let form = v_flex()
            .w_full()
            .max_w(px(if choosing { 440. } else { 372. }))
            .gap(px(if compact { 16. } else { 36. }))
            .when(!choosing, |form| {
                form.child(
                    h_flex()
                        .gap(px(10.))
                        .text_size(px(22.))
                        .font_weight(FontWeight::BOLD)
                        .child(
                            svg()
                                .data(include_bytes!("../assets/sign_in/mark.svg"))
                                .w(px(26.))
                                .h(px(31.))
                                .text_color(white()),
                        )
                        .child(
                            Label::new("Scroll Rack")
                                .line_height(px(28.))
                                .text_color(white()),
                        ),
                )
            })
            .child(body);
        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(rgb(BACKGROUND))
            .text_color(white())
            .track_focus(&self.page_focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let stays = matches!(this.step, Step::Linking { .. } | Step::Username { .. });
                if event.keystroke.key == "escape" && !stays {
                    cx.emit(DismissEvent);
                    cx.stop_propagation();
                }
            }))
            .when(wide, |page| page.child(artwork(width, height)))
            .child(
                div()
                    .id("sign-in")
                    .absolute()
                    .inset_0()
                    .top(px(TITLE_BAR_HEIGHT))
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .min_h_full()
                            .w_full()
                            .when(wide, |pane| pane.w(px(width * 0.51)))
                            .px_5()
                            .pt_3()
                            .pb(px(if compact { 12. } else { 56. }))
                            .items_center()
                            .justify_center()
                            .child(form),
                    ),
            )
            .child(
                TitleBar::new()
                    .h(px(TITLE_BAR_HEIGHT))
                    .border_0()
                    // The system draws the traffic lights on macOS. Elsewhere
                    // the title bar draws the buttons in the theme foreground.
                    .when(cfg!(target_os = "macos") || cx.theme().is_dark(), |bar| {
                        bar.bg(white().opacity(0.))
                    }),
            )
    }
}

/// Light in Magic's five colors around a planeswalker symbol, whose outline
/// keeps rippling outward.
///
/// The ripples are shade laid over drifting glows. GPUI moves all of these
/// sprites on the animation clock without laying out the form again, and holds
/// their starting poses when Reduce Motion is on.
fn artwork(width: f32, height: f32) -> impl IntoElement {
    const GLOW: f32 = 256.;
    /// Large enough to stay sharp when stretched over the window.
    const RIPPLES: f32 = 640.;
    /// How much larger each ripple in `ripples.svg` is than the next one in.
    const RATIO: f32 = 1.5;
    let span = width.min(height * 1.6);
    // One unit of the drawings, which share their origin.
    let unit = span / 256.;
    let x = width * 0.735;
    let y = height * 0.465;
    let glow =
        |color: u32, at: (f32, f32), extent: (f32, f32), angle: f32, drift: (f32, f32), period| {
            let scale = size(span * extent.0 / GLOW, span * extent.1 / GLOW);
            let start = Transformation::scale(scale).with_rotation(radians(angle));
            let end = start
                .with_rotation(radians(angle + 0.21))
                .with_translation(point(px(span * drift.0), px(span * drift.1)));
            svg()
                .data(include_bytes!("../assets/sign_in/glow.svg"))
                .absolute()
                .size(px(GLOW))
                .left(px(x + span * at.0 - GLOW / 2.))
                .top(px(y + span * at.1 - GLOW / 2.))
                .text_color(rgb(color))
                .with_timed_transformation(
                    TimedTransformation::new(Duration::from_secs(period))
                        .from(start)
                        .to(end)
                        .with_easing(Easing::EaseInOut)
                        .alternate()
                        .with_max_fps(30.),
                )
        };
    let symbol = |image: &[u8]| {
        svg()
            .data(image)
            .absolute()
            .left(px(x - unit * 35.))
            .top(px(y - unit * 68.))
            .w(px(unit * 70.))
            .h(px(unit * 126.))
    };
    // The colors around the symbol, reflected on one side of it.
    let sheen = |color: u32, side: f32, period| {
        let pose = Transformation::scale(size(side, 1.));
        symbol(include_bytes!("../assets/sign_in/sheen.svg"))
            .text_color(rgb(color))
            .with_timed_transformation(
                TimedTransformation::new(Duration::from_secs(period))
                    .from(pose.with_alpha(0.55))
                    .to(pose.with_alpha(0.25))
                    .with_easing(Easing::EaseInOut)
                    .alternate()
                    .with_max_fps(30.),
            )
    };
    let ripples = |scale: f32| Transformation::scale(size(scale, scale));
    // The shade has to reach past the glows even at its smallest.
    let near = unit * 320. / RIPPLES;
    div()
        .absolute()
        .inset_0()
        .children([
            // Blue, green, black, red (in two parts) and white.
            glow(
                0x1636f0,
                (-0.11, -0.09),
                (0.74, 0.92),
                0.3,
                (0.05, 0.04),
                17,
            ),
            glow(
                0x00bd8a,
                (-0.20, 0.23),
                (0.46, 0.62),
                0.5,
                (0.04, -0.08),
                13,
            ),
            glow(
                0x7d1fe8,
                (0.05, -0.23),
                (0.66, 0.62),
                -0.4,
                (-0.05, 0.05),
                15,
            ),
            glow(
                0xff2440,
                (0.19, -0.01),
                (0.58, 0.84),
                -0.4,
                (-0.05, -0.04),
                11,
            ),
            glow(
                0xff7a1c,
                (0.13, 0.17),
                (0.42, 0.62),
                -0.5,
                (-0.04, -0.05),
                12,
            ),
            glow(0xffe6b0, (0., 0.17), (0.17, 0.66), -0.1, (0.01, -0.03), 9),
        ])
        .child(
            svg()
                .data(include_bytes!("../assets/sign_in/ripples.svg"))
                .absolute()
                .size(px(RIPPLES))
                .left(px(x - RIPPLES / 2.))
                .top(px(y - RIPPLES / 2.))
                .text_color(rgb(BACKGROUND))
                .with_timed_transformation(
                    // Every ripple ends where the one outside it began, so
                    // starting over doesn't show.
                    TimedTransformation::new(Duration::from_secs(16))
                        .from(ripples(near))
                        .to(ripples(near * RATIO))
                        .with_max_fps(30.),
                ),
        )
        // Ripples come out from under a dark plate.
        .child(symbol(include_bytes!("../assets/sign_in/plate.svg")).text_color(rgb(BACKGROUND)))
        .child(symbol(include_bytes!("../assets/sign_in/spark.svg")).text_color(rgb(0xfff2d8)))
        .child(sheen(0x7d86ff, 1., 13))
        .child(sheen(0xff6a6a, -1., 11))
        // The form stays on plain dark.
        .child(
            div()
                .absolute()
                .h_full()
                .left_0()
                .w(px(width * 0.58))
                .bg(linear_gradient(
                    90.,
                    linear_color_stop(rgb(BACKGROUND), 0.7),
                    linear_color_stop(rgb(BACKGROUND).opacity(0.), 1.),
                )),
        )
}

/// The digits of a pasted code, whatever was around them.
fn digits(code: &str) -> String {
    code.chars().filter(char::is_ascii_digit).collect()
}

//! The Friends tab: on the left, your username and whether friends can see
//! your collection, adding a friend, requests, friends and blocked people;
//! on the right, the selected friend's collection, read-only (the
//! Collection tab's view, see [`Source::Friend`]).
//!
//! Signed out it explains that friends need an account. Everything shown
//! comes from [`Friends`]' snapshot, so it works offline; actions go to the
//! server and say how they went where they were asked.

use std::collections::{HashMap, HashSet};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, h_flex, label::Label, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, TestSupportExt as _, Window,
    div, px,
};
use scrollrack_core::friends::{FriendSummary, Snapshot};
use scrollrack_core::ids::now_ms;
use scrollrack_core::model::Finish;
use scrollrack_core::sync::protocol::validate::normalize_username;
use scrollrack_core::sync::protocol::{
    ErrorCode, MAX_USERNAME, MIN_USERNAME, RequestOutcome, Visibility,
};

use crate::account_dialog;
use crate::card_detail::Listed;
use crate::collection_view::{CollectionEvent, CollectionView, Source};
use crate::dialogs;
use crate::friends::Friends;
use crate::image_cache::LruImageCache;
use crate::sync::{Acted, Failure, FailureKind, FriendAction, Health};
use crate::ui;
use crate::updates;
use crate::user_data::UserData;

const SIDEBAR_WIDTH: f32 = 300.;

pub enum FriendsEvent {
    OpenCard { card_id: String, finish: Finish },
}

/// The friend whose collection is open.
struct Open {
    id: String,
    /// `None` while they don't share it.
    collection: Option<Entity<CollectionView>>,
}

pub struct FriendsView {
    friends: Entity<Friends>,
    user: UserData,
    decoded: Entity<LruImageCache>,
    /// Picking or changing the username.
    username: Entity<InputState>,
    editing_username: bool,
    username_error: Option<SharedString>,
    username_task: Option<Task<()>>,
    /// Asked for, until the server has answered.
    visibility_pending: Option<Visibility>,
    visibility_error: Option<SharedString>,
    add: Entity<InputState>,
    /// How the last friend request went.
    add_note: Option<Result<SharedString, SharedString>>,
    add_task: Option<Task<()>>,
    /// People with an action running, by account id.
    busy: HashSet<String>,
    /// Why the last action on someone failed, by account id.
    errors: HashMap<String, SharedString>,
    show_blocked: bool,
    open: Option<Open>,
    /// The card that's open.
    selected_card: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<FriendsEvent> for FriendsView {}

impl FriendsView {
    pub fn new(
        friends: Entity<Friends>,
        user: UserData,
        decoded: Entity<LruImageCache>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let username = cx.new(|cx| InputState::new(window, cx).placeholder("username"));
        let add = cx.new(|cx| InputState::new(window, cx).placeholder("Their username"));
        let subscriptions = vec![
            cx.observe_in(&friends, window, |this, _, window, cx| {
                this.friends_changed(window, cx)
            }),
            cx.subscribe_in(
                &username,
                window,
                |this, _, event, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.save_username(window, cx),
                    InputEvent::Change => {
                        this.username_error = None;
                        cx.notify();
                    }
                    _ => {}
                },
            ),
            cx.subscribe_in(&add, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.add_friend(window, cx),
                InputEvent::Change => {
                    this.add_note = None;
                    cx.notify();
                }
                _ => {}
            }),
        ];
        Self {
            friends,
            user,
            decoded,
            username,
            editing_username: false,
            username_error: None,
            username_task: None,
            visibility_pending: None,
            visibility_error: None,
            add,
            add_note: None,
            add_task: None,
            busy: HashSet::new(),
            errors: HashMap::new(),
            show_blocked: false,
            open: None,
            selected_card: None,
            _subscriptions: subscriptions,
        }
    }

    /// The tab was opened.
    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.friends.update(cx, |friends, cx| friends.refresh(cx));
        if self.wants_username(cx) {
            self.username.update(cx, |i, cx| i.focus(window, cx));
        }
    }

    pub fn set_selected(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.selected_card = id.clone();
        if let Some(collection) = self.open.as_ref().and_then(|o| o.collection.clone()) {
            collection.update(cx, |c, cx| c.set_selected(id, cx));
        }
    }

    /// The cards listed in the open friend's collection, in order.
    pub fn listed(&self, cx: &App) -> Vec<Listed> {
        (self.open.as_ref())
            .and_then(|o| o.collection.as_ref())
            .map_or_else(Vec::new, |c| c.read(cx).listed())
    }

    #[cfg(test)]
    pub fn username_box(&self) -> Entity<InputState> {
        self.username.clone()
    }

    #[cfg(test)]
    pub fn add_box(&self) -> Entity<InputState> {
        self.add.clone()
    }

    /// The open friend's collection, if they share it.
    #[cfg(test)]
    pub fn collection(&self) -> Option<Entity<CollectionView>> {
        self.open.as_ref()?.collection.clone()
    }

    fn snapshot<'a>(&self, cx: &'a App) -> Option<&'a Snapshot> {
        self.friends.read(cx).snapshot()
    }

    fn wants_username(&self, cx: &App) -> bool {
        self.snapshot(cx)
            .is_some_and(|s| s.profile.username.is_none())
    }

    /// Keep what's shown in step with the snapshot: a friend who's gone, or
    /// who stopped or started sharing.
    fn friends_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let friends = self.friends.read(cx);
        if !friends.signed_in() {
            self.open = None;
            self.editing_username = false;
            self.username_error = None;
            self.username_task = None;
            self.visibility_pending = None;
            self.visibility_error = None;
            self.add_note = None;
            self.add_task = None;
            self.busy.clear();
            self.errors.clear();
            cx.notify();
            return;
        }
        let Some(snapshot) = friends.snapshot() else {
            return;
        };
        if let Some(open) = &self.open {
            match snapshot.friends.iter().find(|f| f.id == open.id) {
                None => self.open = None,
                Some(friend) => {
                    let friend = friend.clone();
                    self.sync_open(&friend, window, cx);
                }
            }
        }
        cx.notify();
    }

    fn select(&mut self, friend: &FriendSummary, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.as_ref().is_some_and(|o| o.id == friend.id) {
            return;
        }
        self.open = Some(Open {
            id: friend.id.clone(),
            collection: None,
        });
        self.sync_open(friend, window, cx);
        cx.notify();
    }

    /// Called by the parent while it renders.
    pub fn set_width(&mut self, width: Pixels, cx: &mut Context<Self>) {
        if let Some(collection) = self.open.as_ref().and_then(|o| o.collection.as_ref()) {
            let width = width - px(SIDEBAR_WIDTH);
            collection.update(cx, |collection, _| collection.set_width(width));
        }
    }

    /// Make the open friend's collection view, or drop it, as they share or
    /// not.
    fn sync_open(&mut self, friend: &FriendSummary, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &mut self.open else { return };
        match (&open.collection, friend.shares_collection) {
            (None, true) => {
                let source = Source::Friend {
                    friends: self.friends.clone(),
                    id: friend.id.clone(),
                    username: friend.username.clone(),
                };
                let (user, decoded) = (self.user.clone(), self.decoded.clone());
                let selected = self.selected_card.clone();
                let collection = cx.new(|cx| {
                    let mut view = CollectionView::new(user, source, decoded, window, cx);
                    view.set_selected(selected, cx);
                    view
                });
                // Its cards are listed as this view's, see [`Self::listed`].
                cx.observe(&collection, |_, _, cx| cx.notify()).detach();
                cx.subscribe(&collection, |_, _, event, cx| match event {
                    CollectionEvent::OpenCard { card_id, finish } => {
                        let (card_id, finish) = (card_id.clone(), *finish);
                        cx.emit(FriendsEvent::OpenCard { card_id, finish })
                    }
                })
                .detach();
                open.collection = Some(collection);
            }
            (Some(_), false) => open.collection = None,
            (Some(collection), true) => {
                collection.update(cx, |view, cx| view.set_username(&friend.username, cx));
            }
            (None, false) => {}
        }
    }

    // Actions.

    /// Do `action` about the person `id`, showing a failure next to them.
    fn act(&mut self, id: String, action: FriendAction, cx: &mut Context<Self>) {
        if !self.busy.insert(id.clone()) {
            return;
        }
        self.errors.remove(&id);
        let task = self
            .friends
            .update(cx, |friends, cx| friends.act(action, cx));
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.busy.remove(&id);
                if let Err(e) = result
                    && !lost(&e)
                {
                    this.errors.insert(id, e.message);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn start_editing_username(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self
            .snapshot(cx)
            .and_then(|s| s.profile.username.clone())
            .unwrap_or_default();
        self.editing_username = true;
        self.username_error = None;
        self.username.update(cx, |i, cx| {
            i.set_value(current, window, cx);
            i.focus(window, cx);
        });
        cx.notify();
    }

    fn cancel_editing_username(&mut self, cx: &mut Context<Self>) {
        self.editing_username = false;
        self.username_error = None;
        self.username_task = None;
        cx.notify();
    }

    fn save_username(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.username_task.is_some() || !(self.editing_username || self.wants_username(cx)) {
            return;
        }
        let typed = self.username.read(cx).value().to_string();
        let Some(name) = normalize_username(&typed) else {
            self.username_error = Some(invalid_username().into());
            cx.notify();
            return;
        };
        let current = self.snapshot(cx).and_then(|s| s.profile.username.clone());
        if current.as_deref() == Some(name.as_str()) {
            self.cancel_editing_username(cx);
            return;
        }
        let task = self.friends.update(cx, |friends, cx| {
            friends.act(FriendAction::SetUsername(name), cx)
        });
        self.username_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.username_task = None;
                match result {
                    Ok(_) => {
                        this.editing_username = false;
                        this.username_error = None;
                        this.username
                            .update(cx, |i, cx| i.set_value("", window, cx));
                    }
                    Err(e) if lost(&e) => {}
                    Err(e) => this.username_error = Some(e.message),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn set_visibility(&mut self, shared: bool, cx: &mut Context<Self>) {
        if self.visibility_pending.is_some() {
            return;
        }
        let visibility = if shared {
            Visibility::Friends
        } else {
            Visibility::Private
        };
        self.visibility_pending = Some(visibility);
        self.visibility_error = None;
        let task = self.friends.update(cx, |friends, cx| {
            friends.act(FriendAction::SetVisibility(visibility), cx)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.visibility_pending = None;
                if let Err(e) = result
                    && !lost(&e)
                {
                    this.visibility_error = Some(e.message);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn add_friend(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.add_task.is_some() {
            return;
        }
        let typed = self.add.read(cx).value().to_string();
        if typed.trim().is_empty() {
            return;
        }
        let Some(name) = normalize_username(&typed) else {
            self.add_note = Some(Err(invalid_username().into()));
            cx.notify();
            return;
        };
        let own = self.snapshot(cx).and_then(|s| s.profile.username.clone());
        if own.as_deref() == Some(name.as_str()) {
            self.add_note = Some(Err("That's your own username.".into()));
            cx.notify();
            return;
        }
        self.add_note = None;
        let task = self.friends.update(cx, |friends, cx| {
            friends.act(FriendAction::SendRequest(name.clone()), cx)
        });
        self.add_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.add_task = None;
                this.add_note = match result {
                    Ok(acted) => {
                        this.add.update(cx, |i, cx| i.set_value("", window, cx));
                        Some(Ok(match acted {
                            Acted::Request(RequestOutcome::Sent) => {
                                format!("Request sent to {name}.")
                            }
                            Acted::Request(RequestOutcome::Friends) => {
                                format!("You're now friends with {name}.")
                            }
                            Acted::Request(RequestOutcome::AlreadyFriends) => {
                                format!("You're already friends with {name}.")
                            }
                            _ => "Done.".to_string(),
                        }
                        .into()))
                    }
                    Err(e) if lost(&e) => None,
                    Err(e) if e.code == Some(ErrorCode::NotFound) => {
                        Some(Err(format!("Nobody has the username {name}.").into()))
                    }
                    Err(e) => Some(Err(e.message)),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Ask, then remove the friend `id`.
    pub(crate) fn remove_friend(
        &mut self,
        id: &str,
        username: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        let id = id.to_string();
        dialogs::confirm(
            format!("Remove {username} from your friends?"),
            "You stop seeing each other's collections. You can send them a request again later.",
            "Remove",
            window,
            cx,
            move |_, cx| {
                let id = id.clone();
                let _ = this.update(cx, |this, cx| {
                    this.act(id.clone(), FriendAction::RemoveFriend(id), cx)
                });
            },
        );
    }

    /// Ask, then block the person `id`.
    pub(crate) fn block(
        &mut self,
        id: &str,
        username: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        let id = id.to_string();
        dialogs::confirm(
            format!("Block {username}?"),
            "This ends your friendship and any requests between you, and they can't send you \
             new ones. They aren't told.",
            "Block",
            window,
            cx,
            move |_, cx| {
                let id = id.clone();
                let _ = this.update(cx, |this, cx| {
                    this.act(id.clone(), FriendAction::Block(id), cx)
                });
            },
        );
    }

    // Rendering.

    fn render_signed_out(&self, cx: &mut Context<Self>) -> AnyElement {
        let account = self.friends.read(cx).account().clone();
        let state = account.read(cx);
        let (title, text) = if state.expired().is_some() {
            (
                "Signed out",
                "This device was signed out of your account. Sign in again to see your friends.",
            )
        } else if !state.is_available() {
            // Without a server there's no button to sign in with, here or in
            // the title bar.
            (
                "Friends need an account",
                "Scroll Rack was started without an account server, so there's nowhere to sign in. \
                 Set SCROLLRACK_SERVER to the server's address and open Scroll Rack again.",
            )
        } else {
            (
                "Friends need an account",
                "Sign in to add friends by their username and see the collections they share. \
                 Your own collection stays private unless you choose to share it.",
            )
        };
        let button = state.is_available().then(|| {
            Button::new("friends-sign-in")
                .primary()
                .small()
                .label("Sign in…")
                .on_click(move |_, window, cx| account_dialog::open(&account, window, cx))
        });
        empty_state(title, text, cx)
            .children(button.map(|b| div().pt_2().child(b)))
            .into_any_element()
    }

    fn render_unloaded(&self, cx: &mut Context<Self>) -> AnyElement {
        let friends = self.friends.read(cx);
        match friends.failure() {
            Some(failure) if !friends.refreshing() => {
                let message = problem(failure, cx);
                empty_state("Couldn't load your friends", message, cx)
                    .child(
                        div().pt_2().child(
                            Button::new("friends-retry")
                                .outline()
                                .small()
                                .label("Try again")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.friends.update(cx, |f, cx| f.refresh(cx))
                                })),
                        ),
                    )
                    .into_any_element()
            }
            _ => message("Loading your friends…", cx),
        }
    }

    fn render_pick_username(&self, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.username_task.is_some();
        let empty = self.username.read(cx).value().trim().is_empty();
        let theme = cx.theme();
        empty_state(
            "Choose a username",
            "Friends find you by your username. It's all they see of your account: your email \
             address stays private.",
            cx,
        )
        .child(
            h_flex()
                .pt_2()
                .w(px(360.))
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .child(ui::text_box(&self.username).disabled(busy)),
                )
                .child(
                    Button::new("friends-save-username")
                        .primary()
                        .label("Continue")
                        .loading(busy)
                        .disabled(empty)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.save_username(window, cx)),
                        ),
                ),
        )
        .child(match &self.username_error {
            Some(e) => Label::new(e.clone()).text_sm().text_color(theme.danger),
            None => Label::new(username_rule())
                .text_xs()
                .text_color(theme.muted_foreground),
        })
        .into_any_element()
    }

    fn render_you(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let name = snapshot.profile.username.clone().unwrap_or_default();
        let username: AnyElement = if self.editing_username {
            let busy = self.username_task.is_some();
            v_flex()
                .gap_2()
                .child(ui::text_box(&self.username).disabled(busy))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("friends-save-username")
                                .primary()
                                .small()
                                .label("Save")
                                .loading(busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_username(window, cx)
                                })),
                        )
                        .child(
                            Button::new("friends-cancel-username")
                                .ghost()
                                .small()
                                .label("Cancel")
                                .disabled(busy)
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.cancel_editing_username(cx)),
                                ),
                        ),
                )
                .children(self.username_error.clone().map(|e| error_text(e, cx)))
                .into_any_element()
        } else {
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    Label::new(name)
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .truncate(),
                )
                .child(
                    Button::new("friends-change-username")
                        .ghost()
                        .small()
                        .label("Change")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.start_editing_username(window, cx)
                        })),
                )
                .into_any_element()
        };
        let visibility = self
            .visibility_pending
            .unwrap_or(snapshot.profile.collection_visibility);
        let shared = visibility == Visibility::Friends;
        let explanation = if shared {
            "Every friend can see your cards, how many you have, and all your groups, wishlists \
             included. They can't change anything."
        } else {
            "Your collection and groups are private: only you can see them."
        };
        v_flex()
            .gap_2()
            .child(section_title("You", cx))
            .child(username)
            .child(
                Switch::new("friends-visibility")
                    .label("Share my collection and groups")
                    .checked(shared)
                    .disabled(self.visibility_pending.is_some())
                    .on_click(
                        cx.listener(|this, checked: &bool, _, cx| {
                            this.set_visibility(*checked, cx)
                        }),
                    ),
            )
            .child(
                Label::new(explanation)
                    .text_xs()
                    .text_color(theme.muted_foreground),
            )
            .children(self.visibility_error.clone().map(|e| error_text(e, cx)))
            .into_any_element()
    }

    fn render_add(&self, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.add_task.is_some();
        let empty = self.add.read(cx).value().trim().is_empty();
        let theme = cx.theme();
        let note = self.add_note.clone().map(|note| match note {
            Ok(text) => Label::new(text)
                .text_xs()
                .text_color(theme.muted_foreground),
            Err(text) => Label::new(text).text_xs().text_color(theme.danger),
        });
        v_flex()
            .gap_2()
            .child(section_title("Add a friend", cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(ui::text_box(&self.add).disabled(busy)),
                    )
                    .child(
                        Button::new("friends-add")
                            .outline()
                            .small()
                            .label("Send request")
                            .loading(busy)
                            .disabled(empty)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add_friend(window, cx)),
                            ),
                    ),
            )
            .children(note)
            .into_any_element()
    }

    fn render_incoming(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> Option<AnyElement> {
        if snapshot.incoming.is_empty() {
            return None;
        }
        let rows: Vec<AnyElement> = snapshot
            .incoming
            .iter()
            .map(|request| {
                let (id, name) = (request.id.clone(), request.username.clone());
                let busy = self.busy.contains(&id);
                let (accept, decline, block) = (id.clone(), id.clone(), id.clone());
                v_flex()
                    .id(ElementId::Name(format!("incoming-{id}").into()))
                    .gap_1()
                    .child(
                        Label::new(name.clone())
                            .id(ElementId::Name(format!("incoming-name-{id}").into()))
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .truncate(),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new(ElementId::Name(format!("accept-{id}").into()))
                                    .primary()
                                    .small()
                                    .label("Accept")
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let id = accept.clone();
                                        this.act(id.clone(), FriendAction::Accept(id), cx)
                                    })),
                            )
                            .child(
                                Button::new(ElementId::Name(format!("decline-{id}").into()))
                                    .outline()
                                    .small()
                                    .label("Decline")
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let id = decline.clone();
                                        this.act(id.clone(), FriendAction::DeleteRequest(id), cx)
                                    })),
                            )
                            .child(div().flex_1())
                            .child(
                                Button::new(ElementId::Name(format!("block-{id}").into()))
                                    .ghost()
                                    .small()
                                    .label("Block…")
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.block(&block, &name, window, cx)
                                    })),
                            ),
                    )
                    .children(self.errors.get(&id).map(|e| {
                        error_text(e.clone(), cx)
                            .id(ElementId::Name(format!("incoming-error-{id}").into()))
                    }))
                    .into_any_element()
            })
            .collect();
        Some(
            v_flex()
                .gap_3()
                .child(section_title(
                    format!("Friend requests ({})", rows.len()),
                    cx,
                ))
                .children(rows)
                .into_any_element(),
        )
    }

    fn render_outgoing(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> Option<AnyElement> {
        if snapshot.outgoing.is_empty() {
            return None;
        }
        let rows: Vec<AnyElement> = snapshot
            .outgoing
            .iter()
            .map(|request| {
                let id = request.id.clone();
                let cancel = id.clone();
                self.person_row(
                    &id,
                    &request.username,
                    Button::new(ElementId::Name(format!("cancel-{id}").into()))
                        .ghost()
                        .small()
                        .label("Cancel")
                        .disabled(self.busy.contains(&id))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let id = cancel.clone();
                            this.act(id.clone(), FriendAction::DeleteRequest(id), cx)
                        })),
                    cx,
                )
            })
            .collect();
        Some(
            v_flex()
                .gap_1()
                .child(section_title("Sent requests", cx))
                .children(rows)
                .into_any_element(),
        )
    }

    /// A name with one button, and what went wrong with it.
    fn person_row(
        &self,
        id: &str,
        name: &str,
        button: Button,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .id(ElementId::Name(format!("person-{id}").into()))
            .child(
                h_flex()
                    .gap_2()
                    .min_h(px(28.))
                    .items_center()
                    .child(
                        Label::new(name.to_string())
                            .id(ElementId::Name(format!("person-name-{id}").into()))
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .truncate(),
                    )
                    .child(button),
            )
            .children(self.errors.get(id).map(|e| {
                error_text(e.clone(), cx).id(ElementId::Name(format!("person-error-{id}").into()))
            }))
            .into_any_element()
    }

    fn render_friends(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let open = self.open.as_ref().map(|o| o.id.as_str());
        let rows: Vec<AnyElement> = snapshot
            .friends
            .iter()
            .map(|friend| {
                let id = friend.id.clone();
                let sub = if !friend.shares_collection {
                    "Collection is private".to_string()
                } else if friend.collection_synced_at.is_none() {
                    "Shares their collection".to_string()
                } else {
                    format!(
                        "Shares their collection · {}",
                        ui::plural(
                            friend.copies.min(u64::from(u32::MAX)) as u32,
                            "copy",
                            "copies"
                        )
                    )
                };
                let selected = open == Some(id.as_str());
                let target = friend.clone();
                let menu_friend = friend.clone();
                let this = cx.entity().downgrade();
                v_flex()
                    .child(
                        h_flex()
                            .id(ElementId::Name(format!("friend-{id}").into()))
                            .gap_2()
                            .px_2()
                            .py_1()
                            .mx(px(-8.))
                            .rounded(theme.radius)
                            .items_center()
                            .cursor_pointer()
                            .when(selected, |s| s.bg(theme.secondary))
                            .hover(|s| s.bg(theme.secondary_hover))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.select(&target, window, cx)
                            }))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        Label::new(friend.username.clone())
                                            .id(ElementId::Name(format!("friend-name-{id}").into()))
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .truncate(),
                                    )
                                    .child(
                                        Label::new(sub)
                                            .id(ElementId::Name(format!("friend-note-{id}").into()))
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .truncate(),
                                    ),
                            )
                            .child(
                                Button::new(ElementId::Name(format!("friend-menu-{id}").into()))
                                    .icon(IconName::Ellipsis)
                                    .ghost()
                                    .small()
                                    .disabled(self.busy.contains(&id))
                                    .dropdown_menu(move |menu, _, _| {
                                        let item = |label: &'static str, block: bool| {
                                            let this = this.clone();
                                            let friend = menu_friend.clone();
                                            PopupMenuItem::new(label).on_click(
                                                move |_, window, cx| {
                                                    let (id, name) = (&friend.id, &friend.username);
                                                    let _ = this.update(cx, |this, cx| {
                                                        if block {
                                                            this.block(id, name, window, cx)
                                                        } else {
                                                            this.remove_friend(id, name, window, cx)
                                                        }
                                                    });
                                                },
                                            )
                                        };
                                        menu.item(item("Remove friend…", false))
                                            .item(item("Block…", true))
                                    }),
                            )
                            .test_support(),
                    )
                    .children(self.errors.get(&id).map(|e| {
                        error_text(e.clone(), cx)
                            .id(ElementId::Name(format!("friend-error-{id}").into()))
                    }))
                    .into_any_element()
            })
            .collect();
        let empty = rows.is_empty().then(|| {
            Label::new("No friends yet.")
                .text_xs()
                .text_color(theme.muted_foreground)
        });
        v_flex()
            .gap_1()
            .child(section_title(
                format!("Friends ({})", snapshot.friends.len()),
                cx,
            ))
            .children(empty)
            .children(rows)
            .into_any_element()
    }

    fn render_blocked(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> Option<AnyElement> {
        if snapshot.blocked.is_empty() {
            return None;
        }
        let rows: Vec<AnyElement> = if self.show_blocked {
            snapshot
                .blocked
                .iter()
                .map(|person| {
                    let id = person.id.clone();
                    let unblock = id.clone();
                    self.person_row(
                        &id,
                        &person.username,
                        Button::new(ElementId::Name(format!("unblock-{id}").into()))
                            .ghost()
                            .small()
                            .label("Unblock")
                            .disabled(self.busy.contains(&id))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let id = unblock.clone();
                                this.act(id.clone(), FriendAction::Unblock(id), cx)
                            })),
                        cx,
                    )
                })
                .collect()
        } else {
            Vec::new()
        };
        let theme = cx.theme();
        Some(
            v_flex()
                .gap_1()
                .child(
                    h_flex()
                        .id("friends-blocked-toggle")
                        .gap_1()
                        .items_center()
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_blocked = !this.show_blocked;
                            cx.notify();
                        }))
                        .child(
                            gpui_kit::component::Icon::new(if self.show_blocked {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .xsmall(),
                        )
                        .child(Label::new(format!("Blocked ({})", snapshot.blocked.len())))
                        .test_support(),
                )
                .children(rows)
                .into_any_element(),
        )
    }

    /// How the last refresh went, when it didn't; or that syncing is
    /// offline, which leaves friends as they were too.
    fn render_status(&self, snapshot: &Snapshot, cx: &App) -> Option<AnyElement> {
        let friends = self.friends.read(cx);
        let offline = matches!(friends.account().read(cx).health(), Health::Offline);
        let problem = match friends.failure() {
            Some(failure) if failure.kind != FailureKind::Offline => problem(failure, cx),
            Some(_) => SharedString::from("Offline"),
            None if offline => SharedString::from("Offline"),
            None => return None,
        };
        let theme = cx.theme();
        Some(
            div()
                .px_5()
                .py_2()
                .border_t_1()
                .border_color(theme.border)
                .child(
                    Label::new(format!(
                        "{problem}. Last updated {}.",
                        account_dialog::ago(snapshot.refreshed_at, now_ms())
                    ))
                    .text_xs()
                    .text_color(theme.muted_foreground),
                )
                .into_any_element(),
        )
    }

    fn render_sidebar(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let sections = v_flex()
            .px_5()
            .pb_5()
            .gap_5()
            .child(self.render_you(snapshot, cx))
            .child(self.render_add(cx))
            .children(self.render_incoming(snapshot, cx))
            .children(self.render_outgoing(snapshot, cx))
            .child(self.render_friends(snapshot, cx))
            .children(self.render_blocked(snapshot, cx));
        v_flex()
            .w(px(SIDEBAR_WIDTH))
            .flex_none()
            .h_full()
            .border_r_1()
            .border_color(theme.border)
            .child(
                h_flex().px_5().pt_4().pb_3().child(
                    Label::new("Friends")
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD),
                ),
            )
            .child(
                div()
                    .id("friends-sidebar")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(sections),
            )
            .children(self.render_status(snapshot, cx))
            .into_any_element()
    }

    fn render_pane(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> AnyElement {
        let open = self
            .open
            .as_ref()
            .and_then(|o| Some((o, snapshot.friends.iter().find(|f| f.id == o.id)?)));
        match open {
            Some((open, _)) if open.collection.is_some() => {
                open.collection.clone().unwrap().into_any_element()
            }
            Some((_, friend)) => empty_state(
                format!("{} keeps their collection private", friend.username),
                "You'll see it here if they share it with their friends.",
                cx,
            )
            .into_any_element(),
            None if snapshot.friends.is_empty() => empty_state(
                "No friends yet",
                "Add friends by their username. The collections they share show up here.",
                cx,
            )
            .into_any_element(),
            None => empty_state(
                "Pick a friend",
                "Their collection shows up here, if they share it.",
                cx,
            )
            .into_any_element(),
        }
    }
}

impl Render for FriendsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let friends = self.friends.read(cx);
        let (signed_in, snapshot) = (friends.signed_in(), friends.snapshot().cloned());
        if !signed_in {
            return self.render_signed_out(cx);
        }
        let Some(snapshot) = snapshot else {
            return self.render_unloaded(cx);
        };
        if snapshot.profile.username.is_none() {
            return self.render_pick_username(cx);
        }
        h_flex()
            .size_full()
            .items_start()
            .child(self.render_sidebar(&snapshot, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(self.render_pane(&snapshot, cx)),
            )
            .into_any_element()
    }
}

/// What to say about `failure`, without a period.
fn problem(failure: &Failure, cx: &App) -> SharedString {
    match failure.kind {
        FailureKind::Outdated => {
            let (text, _) = updates::too_old(cx);
            text.trim_end_matches('.').to_string().into()
        }
        _ => failure.message.clone(),
    }
}

/// The sign-in is over; the account says so, not the row.
pub(crate) fn lost(failure: &Failure) -> bool {
    matches!(failure.kind, FailureKind::Expired | FailureKind::SignedOut)
}

pub(crate) fn username_rule() -> String {
    format!("{MIN_USERNAME} to {MAX_USERNAME} letters, digits or _, starting with a letter.")
}

/// Worded as the server's refusal is.
pub(crate) fn invalid_username() -> String {
    format!(
        "Usernames are {MIN_USERNAME} to {MAX_USERNAME} letters, digits or _, starting with a \
         letter"
    )
}

/// A calm, centered title and explanation, as the other tabs show when
/// they have nothing to list.
fn empty_state(
    title: impl Into<SharedString>,
    text: impl Into<SharedString>,
    cx: &App,
) -> gpui_kit::Div {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_2()
        .child(
            Label::new(title)
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(
            Label::new(text)
                .max_w(px(440.))
                .text_sm()
                .text_center()
                .text_color(cx.theme().muted_foreground),
        )
}

/// Labels are told apart by where they're made, hence `track_caller`; those
/// in lists get an id.
#[track_caller]
fn error_text(text: SharedString, cx: &App) -> Label {
    Label::new(text).text_xs().text_color(cx.theme().danger)
}

fn message(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    div()
        .p_5()
        .child(
            Label::new(text)
                .text_sm()
                .text_color(cx.theme().muted_foreground),
        )
        .into_any_element()
}

/// As [`ui::section_title`], readable by tests.
#[track_caller]
fn section_title(title: impl Into<SharedString>, cx: &App) -> Label {
    Label::new(title)
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
}

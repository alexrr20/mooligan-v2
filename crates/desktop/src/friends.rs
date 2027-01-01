//! Friends as the app keeps track of them: the last snapshot of the signed-in
//! account's friends, requests and blocks (from the user database, so it
//! shows offline), when to refresh it from the server, and the actions.
//!
//! Like syncing, this asks the server nothing while signed out, and failures
//! are a quiet state: the views show what was last fetched and when.
//! Refreshing happens after every sync that went through, when the Friends
//! tab is opened, and after each action. The blocking work is
//! [`Backend`](crate::sync::Backend)'s.
//!
//! Public decks are only looked at online: [`Friends::ask`] asks for them, and
//! nothing is kept but how the account's own are doing, in the snapshot.

use gpui_kit::{App, AppContext as _, Context, Entity, Subscription, Task};
use scrollrack_core::friends::Snapshot;
use scrollrack_core::sync::ApiError;
use scrollrack_core::sync::account::{Identity, Link};
use scrollrack_core::sync::protocol::ErrorCode;

use crate::sync::{AccountEvent, AccountSync, Acted, Failure, FailureKind, FriendAction, Server};
use crate::user_data::{UserData, run};

pub struct Friends {
    account: Entity<AccountSync>,
    user: UserData,
    /// The sign-in shown; `None` while signed out.
    identity: Option<Identity>,
    snapshot: Option<Snapshot>,
    /// Goes up whenever friends' data here may have changed, so the views
    /// showing it reload.
    revision: u64,
    refreshing: bool,
    /// The last refresh went through: the snapshot is what the server says,
    /// not just what was kept.
    confirmed: bool,
    /// Refresh once more when the running one is done.
    again: bool,
    /// Why the last refresh failed; cleared by one that works.
    failure: Option<Failure>,
    /// Goes up on every sign-in and sign-out, to recognise results from
    /// before.
    epoch: u64,
    /// The snapshot being read.
    load: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Friends {
    pub fn new(account: Entity<AccountSync>, user: UserData, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.observe(&account, |this, account, cx| {
                this.account_changed(&account, cx)
            }),
            cx.subscribe(&account, |this, _, event, cx| {
                if let AccountEvent::Synced = event {
                    this.refresh(cx);
                }
            }),
        ];
        let mut this = Friends {
            account: account.clone(),
            user,
            identity: None,
            snapshot: None,
            revision: 0,
            refreshing: false,
            confirmed: false,
            again: false,
            failure: None,
            epoch: 0,
            load: None,
            _subscriptions: subscriptions,
        };
        this.account_changed(&account, cx);
        this
    }

    pub fn account(&self) -> &Entity<AccountSync> {
        &self.account
    }

    pub fn signed_in(&self) -> bool {
        self.identity.is_some()
    }

    /// The signed-in account's id.
    pub fn me(&self) -> Option<&str> {
        self.identity.as_ref().map(|i| i.account_id.as_str())
    }

    /// The signed-in account's username, once it has one and it's known here.
    pub fn username(&self) -> Option<&str> {
        self.snapshot()?.profile.username.as_deref()
    }

    /// Whether the signed-in account has no username, for certain: what's kept
    /// here could be from before one was picked on another device.
    pub fn needs_username(&self) -> bool {
        self.confirmed
            && !self.refreshing
            && self.load.is_none()
            && self
                .snapshot()
                .is_some_and(|s| s.profile.username.is_none())
    }

    /// What was last fetched; `None` while signed out or before the first
    /// refresh.
    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.snapshot.as_ref().filter(|_| self.identity.is_some())
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn refreshing(&self) -> bool {
        self.refreshing
    }

    pub fn failure(&self) -> Option<&Failure> {
        self.failure.as_ref()
    }

    /// Follow sign-ins and sign-outs (here or by another program).
    fn account_changed(&mut self, account: &Entity<AccountSync>, cx: &mut Context<Self>) {
        let identity = account.read(cx).link().map(Link::identity);
        if identity == self.identity {
            return;
        }
        self.identity = identity;
        self.epoch += 1;
        self.snapshot = None;
        self.failure = None;
        self.refreshing = false;
        self.confirmed = false;
        self.again = false;
        self.load = None;
        // Signing out deleted what was here; signing in shows what's kept.
        self.changed(cx);
    }

    /// The data here changed: reload the snapshot, and tell the views.
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.revision += 1;
        self.reload(cx);
        cx.notify();
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        if self.identity.is_none() {
            return;
        }
        let user = self.user.clone();
        let epoch = self.epoch;
        self.load = Some(run(
            cx,
            move || user.friends_snapshot(),
            move |this, result, cx| {
                if epoch != this.epoch {
                    return;
                }
                this.load = None;
                match result {
                    Ok(snapshot) => this.snapshot = snapshot,
                    Err(e) => {
                        // The snapshot is still the one from before.
                        this.confirmed = false;
                        eprintln!("friends: can't read them: {e}")
                    }
                }
                cx.notify();
            },
        ));
    }

    /// Ask the server what's new. Nothing while signed out.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(identity) = self.identity.clone() else {
            return;
        };
        if self.refreshing {
            self.again = true;
            return;
        }
        self.refreshing = true;
        let backend = self.account.read(cx).backend();
        let epoch = self.epoch;
        let work = cx.background_spawn({
            let identity = identity.clone();
            async move { backend.refresh_friends(&identity) }
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                if epoch != this.epoch {
                    return;
                }
                this.refreshing = false;
                this.confirmed = result.is_ok();
                match result {
                    Ok(refreshed) => {
                        this.failure = None;
                        if refreshed.social_changed || !refreshed.collections_changed.is_empty() {
                            this.changed(cx);
                        } else {
                            // For the time it was refreshed.
                            this.reload(cx);
                        }
                    }
                    Err(failure) => {
                        // Some of it may have come in before it failed.
                        this.changed(cx);
                        if !this.lost(&identity, &failure, cx) {
                            this.failure = Some(failure);
                        }
                    }
                }
                if std::mem::take(&mut this.again) {
                    this.refresh(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Do `action` on the server, then refresh to show its effect. The task
    /// says how it went, for the view to show where it was asked.
    pub fn act(
        &mut self,
        action: FriendAction,
        cx: &mut Context<Self>,
    ) -> Task<Result<Acted, Failure>> {
        let Some(identity) = self.identity.clone() else {
            return Task::ready(Err(Failure::new(
                FailureKind::SignedOut,
                "you're signed out",
            )));
        };
        let backend = self.account.read(cx).backend();
        let epoch = self.epoch;
        let work = cx.background_spawn({
            let identity = identity.clone();
            async move { backend.friend_action(&identity, &action) }
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                if epoch != this.epoch {
                    return;
                }
                match &result {
                    Ok(Acted::Profile(profile)) => {
                        // Shown at once; the refresh confirms it.
                        if let Some(snapshot) = &mut this.snapshot {
                            snapshot.profile = profile.clone();
                            cx.notify();
                        }
                    }
                    Ok(_) => {}
                    // The lists here are out of date: e.g. the request was
                    // withdrawn meanwhile.
                    Err(failure) if failure.code == Some(ErrorCode::NotFound) => {}
                    Err(failure) => {
                        this.lost(&identity, failure, cx);
                        return;
                    }
                }
                this.refresh(cx);
            });
            result
        })
    }

    /// Ask the server something about public decks. Once that sign-in is over,
    /// so is what was asked for: the task fails then, whatever the answer.
    pub fn ask<T: Send + 'static>(
        &self,
        ask: impl FnOnce(&dyn Server) -> Result<T, ApiError> + Send + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<T, Failure>> {
        let signed_out = || Failure::new(FailureKind::SignedOut, "you're signed out");
        let Some(identity) = self.identity.clone() else {
            return Task::ready(Err(signed_out()));
        };
        let backend = self.account.read(cx).backend();
        let epoch = self.epoch;
        let work = cx.background_spawn({
            let identity = identity.clone();
            async move { backend.ask(&identity, ask) }
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let current = this.update(cx, |this, cx| {
                if epoch != this.epoch {
                    return false;
                }
                if let Err(failure) = &result {
                    this.lost(&identity, failure, cx);
                }
                true
            });
            match current {
                Ok(true) => result,
                _ => Err(signed_out()),
            }
        })
    }

    /// Whether `failure` means the sign-in `identity` is over; then the
    /// account finds out.
    fn lost(&self, identity: &Identity, failure: &Failure, cx: &mut App) -> bool {
        let kind = failure.kind;
        if !matches!(kind, FailureKind::Expired | FailureKind::SignedOut) {
            return false;
        }
        let identity = identity.clone();
        self.account
            .update(cx, |account, cx| account.session_lost(&identity, kind, cx));
        true
    }
}

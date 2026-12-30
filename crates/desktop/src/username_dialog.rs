//! Asking for a username where one is needed: a public deck and a comment have
//! somebody's name on them.

use std::rc::Rc;

use gpui_kit::{App, Entity, Window};
use scrollrack_core::sync::protocol::validate::normalize_username;

use crate::dialogs;
use crate::friends::Friends;
use crate::friends_view::{invalid_username, lost};
use crate::sync::FriendAction;
use crate::ui;

/// What to go on with.
type Then = Rc<dyn Fn(&mut Window, &mut App)>;

/// Ask for a username, then go on with `then` once the account has it. After one
/// that's taken or can't be one, ask again, starting from what was `typed`.
pub fn open(friends: Entity<Friends>, typed: &str, window: &mut Window, cx: &mut App, then: Then) {
    dialogs::open_name_dialog(
        "Pick a username first",
        "Continue",
        typed,
        None,
        window,
        cx,
        move |typed, _, window, cx| {
            let Some(name) = normalize_username(&typed) else {
                ui::notify_error(invalid_username(), window, cx);
                open(friends.clone(), &typed, window, cx, then.clone());
                return;
            };
            let set = friends.update(cx, |friends, cx| {
                friends.act(FriendAction::SetUsername(name), cx)
            });
            let (friends, then) = (friends.clone(), then.clone());
            window
                .spawn(cx, async move |cx| {
                    let result = set.await;
                    let _ = cx.update(|window, cx| match result {
                        Ok(_) => then(window, cx),
                        Err(e) if lost(&e) => {}
                        Err(e) => {
                            ui::notify_error(e.message, window, cx);
                            open(friends, &typed, window, cx, then);
                        }
                    });
                })
                .detach();
        },
    );
}

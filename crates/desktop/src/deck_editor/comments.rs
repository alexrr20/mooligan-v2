//! What people wrote about a public deck, and a box to add to it. Comments are
//! only kept by the server: they're asked for when the pane is opened.

use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, ElementId, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, TestSupportExt as _, Window,
    div, px,
};
use scrollrack_core::ids::{new_id, now_ms};
use scrollrack_core::sync::protocol::validate::comment_text;
use scrollrack_core::sync::protocol::{
    COMMENTS_PER_PAGE, Comment, ErrorCode, MAX_COMMENT, NewComment,
};

use super::primer::TEXT_WIDTH;
use crate::account_dialog::ago;
use crate::dialogs;
use crate::friends::Friends;
use crate::friends_view::lost;
use crate::sync::{Failure, FriendAction};
use crate::ui;
use crate::username_dialog;

pub(super) enum CommentsEvent {
    /// One was added.
    Added,
    /// One was deleted.
    Deleted,
    /// The deck isn't there for the user any more.
    Gone,
}

enum State {
    Loading,
    Loaded,
    Failed(SharedString),
}

pub(crate) struct Comments {
    friends: Entity<Friends>,
    /// Whose deck it is, by account id, and which.
    owner: String,
    deck: String,
    state: State,
    /// Newest first.
    list: Vec<Comment>,
    /// What to ask for older ones with, while there are any.
    before: Option<i64>,
    /// What's being written.
    text: Entity<TextareaState>,
    /// What was last sent, until it's known to have arrived: sent again as it
    /// is, it's still one comment.
    sent: Option<NewComment>,
    sending: bool,
    /// Why it wasn't sent.
    problem: Option<SharedString>,
    /// When the numbers of the user's decks were last fetched, and how many
    /// comments this one had.
    seen: Option<(i64, Option<u64>)>,
    load: Option<Task<()>>,
    older: Option<Task<()>>,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<CommentsEvent> for Comments {}

impl Comments {
    pub(super) fn new(
        friends: Entity<Friends>,
        owner: String,
        deck: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text = cx.new(|cx| TextareaState::new(window, cx).placeholder("Write a comment"));
        let subscriptions = [
            // For the button, and the count of characters.
            cx.observe(&text, |_, _, cx| cx.notify()),
            cx.observe(&friends, Self::friends_changed),
        ];
        let mut this = Self {
            friends,
            owner,
            deck,
            state: State::Loading,
            list: Vec::new(),
            before: None,
            text,
            sent: None,
            sending: false,
            problem: None,
            seen: None,
            load: None,
            older: None,
            _subscriptions: subscriptions,
        };
        this.seen = this.numbers(cx);
        this.reload(cx);
        this
    }

    #[cfg(test)]
    pub fn text_box(&self) -> Entity<TextareaState> {
        self.text.clone()
    }

    /// Whether it's the user's deck.
    fn mine(&self, cx: &Context<Self>) -> bool {
        self.friends.read(cx).me() == Some(&self.owner)
    }

    /// For [`Self::seen`].
    fn numbers(&self, cx: &Context<Self>) -> Option<(i64, Option<u64>)> {
        let snapshot = self.friends.read(cx).snapshot()?;
        let comments = snapshot.decks.get(&self.deck).map(|stats| stats.comments);
        Some((snapshot.refreshed_at, comments))
    }

    /// The numbers of the user's own decks come in after every sync: look again
    /// if they say there's something new, or if it didn't work before.
    fn friends_changed(&mut self, _: Entity<Friends>, cx: &mut Context<Self>) {
        let numbers = self.numbers(cx);
        if numbers != self.seen {
            let new = numbers.map(|n| n.1) != self.seen.map(|n| n.1);
            self.seen = numbers;
            let again = match self.state {
                State::Failed(_) => true,
                // Not from under someone who's reading older ones.
                State::Loaded => new && self.mine(cx) && self.list.len() <= COMMENTS_PER_PAGE,
                State::Loading => false,
            };
            if again {
                self.reload(cx);
            }
        }
        cx.notify();
    }

    /// Fetch the newest comments.
    pub(super) fn reload(&mut self, cx: &mut Context<Self>) {
        let ask = self.ask_for(None, cx);
        self.older = None;
        self.load = Some(cx.spawn(async move |this, cx| {
            let result = ask.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(page) => {
                        this.list = page.comments;
                        this.before = page.before;
                        this.state = State::Loaded;
                    }
                    // What's there is still good to read.
                    Err(_) if matches!(this.state, State::Loaded) => {}
                    Err(e) => this.state = State::Failed(this.explain(&e, cx)),
                }
                cx.notify();
            });
        }));
    }

    fn show_older(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.older.is_some() || self.before.is_none() {
            return;
        }
        let ask = self.ask_for(self.before, cx);
        self.older = Some(cx.spawn_in(window, async move |this, cx| {
            let result = ask.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.older = None;
                match result {
                    Ok(page) => {
                        this.list.extend(page.comments);
                        this.before = page.before;
                    }
                    Err(e) => this.complain(&e, window, cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn ask_for(
        &self,
        before: Option<i64>,
        cx: &mut Context<Self>,
    ) -> Task<Result<scrollrack_core::sync::protocol::CommentsPage, Failure>> {
        let (owner, deck) = (self.owner.clone(), self.deck.clone());
        self.friends.update(cx, |friends, cx| {
            friends.ask(
                move |server| server.deck_comments(&owner, &deck, before),
                cx,
            )
        })
    }

    fn explain(&self, failure: &Failure, cx: &Context<Self>) -> SharedString {
        match failure.code {
            Some(ErrorCode::NotFound) if self.mine(cx) => {
                "Nobody has seen this deck yet: it goes public with the next sync.".into()
            }
            Some(ErrorCode::NotFound) => "This deck isn't public any more.".into(),
            _ => failure.message.clone(),
        }
    }

    fn complain(&self, failure: &Failure, window: &mut Window, cx: &mut Context<Self>) {
        if !lost(failure) {
            ui::notify_error(self.explain(failure, cx), window, cx);
        }
    }

    pub(crate) fn post(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sending {
            return;
        }
        let Some(text) = comment_text(&self.text.read(cx).value()) else {
            return;
        };
        let comment = match self.sent.take() {
            Some(sent) if sent.text == text => sent,
            _ => NewComment { id: new_id(), text },
        };
        self.sent = Some(comment.clone());
        self.sending = true;
        self.problem = None;
        let (owner, deck) = (self.owner.clone(), self.deck.clone());
        let ask = self.friends.update(cx, |friends, cx| {
            friends.ask(
                move |server| server.add_deck_comment(&owner, &deck, &comment),
                cx,
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = ask.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.sending = false;
                match result {
                    Ok(comment) => {
                        this.sent = None;
                        this.text
                            .update(cx, |text, cx| text.set_value("", window, cx));
                        if !this.list.iter().any(|c| c.id == comment.id) {
                            this.list.insert(0, comment);
                            cx.emit(CommentsEvent::Added);
                        }
                    }
                    Err(e) if lost(&e) => {}
                    Err(e) => this.problem = Some(this.explain(&e, cx)),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn delete(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        dialogs::confirm(
            "Delete this comment?",
            "It's gone for everyone.",
            "Delete",
            window,
            cx,
            move |window, cx| {
                let _ = this.update(cx, |this, cx| this.delete_now(id.clone(), window, cx));
            },
        );
    }

    fn delete_now(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let (owner, deck, comment) = (self.owner.clone(), self.deck.clone(), id.clone());
        let ask = self.friends.update(cx, |friends, cx| {
            friends.ask(
                move |server| server.delete_deck_comment(&owner, &deck, &comment),
                cx,
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = ask.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(()) => {
                        this.list.retain(|c| c.id != id);
                        cx.emit(CommentsEvent::Deleted);
                    }
                    Err(e) => this.complain(&e, window, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn block(&mut self, comment: &Comment, window: &mut Window, cx: &mut Context<Self>) {
        let id = comment.author.id.clone();
        let this = cx.entity().downgrade();
        dialogs::confirm(
            format!("Block {}?", comment.author.username),
            "Neither of you sees the other's decks and comments any more, and any friendship or \
             requests between you end. They aren't told.",
            "Block",
            window,
            cx,
            move |window, cx| {
                let _ = this.update(cx, |this, cx| this.block_now(id.clone(), window, cx));
            },
        );
    }

    fn block_now(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let act = self.friends.update(cx, |friends, cx| {
            friends.act(FriendAction::Block(id.clone()), cx)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = act.await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(_) if id == this.owner => cx.emit(CommentsEvent::Gone),
                Ok(_) => {
                    this.list.retain(|c| c.author.id != id);
                    this.reload(cx);
                    cx.notify();
                }
                Err(e) => this.complain(&e, window, cx),
            });
        })
        .detach();
    }

    fn pick_username(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text.clone();
        username_dialog::open(
            self.friends.clone(),
            "",
            window,
            cx,
            Rc::new(move |window, cx| text.update(cx, |text, cx| text.focus(window, cx))),
        );
    }

    /// The box to write in, or what's needed first.
    fn render_box(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let friends = self.friends.read(cx);
        // Unless that's not known yet: the server says so then.
        if friends.snapshot().is_some() && friends.username().is_none() {
            return h_flex()
                .gap_3()
                .child(
                    Label::new("Your comments have your username on them.")
                        .text_sm()
                        .text_color(theme.muted_foreground),
                )
                .child(
                    Button::new("comment-username")
                        .outline()
                        .small()
                        .label("Pick a username…")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.pick_username(window, cx)),
                        ),
                )
                .into_any_element();
        }
        let typed = self.text.read(cx).value();
        let length = typed.trim().chars().count();
        let too_long = length > MAX_COMMENT;
        let note = match &self.problem {
            _ if too_long => Some((
                format!(
                    "{} of {} characters",
                    ui::count(length as u64),
                    ui::count(MAX_COMMENT as u64)
                )
                .into(),
                theme.danger,
            )),
            Some(problem) => Some((problem.clone(), theme.danger)),
            None => None,
        };
        v_flex()
            .gap_2()
            .child(Textarea::new(&self.text).h(px(84.)).disabled(self.sending))
            .child(
                h_flex()
                    .gap_3()
                    .justify_end()
                    .children(note.map(|(note, color): (SharedString, _)| {
                        Label::new(note).text_xs().text_color(color)
                    }))
                    .child(
                        Button::new("comment-post")
                            .primary()
                            .small()
                            .label("Comment")
                            .loading(self.sending)
                            .disabled(comment_text(&typed).is_none())
                            .on_click(cx.listener(|this, _, window, cx| this.post(window, cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_comment(&self, comment: &Comment, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let friends = self.friends.read(cx);
        let me = friends.me();
        let written = me == Some(&comment.author.id);
        let deletable = written || me == Some(&self.owner);
        let id = |what: &str| ElementId::Name(format!("{what}-{}", comment.id).into());
        let menu = (deletable || !written).then(|| {
            let (this, comment) = (cx.entity().downgrade(), comment.clone());
            Button::new(id("comment-menu"))
                .icon(IconName::Ellipsis)
                .ghost()
                .xsmall()
                .accessibility_label("More")
                .dropdown_menu(move |menu, _, _| {
                    let (delete, id) = (this.clone(), comment.id.clone());
                    let (block, comment) = (this.clone(), comment.clone());
                    menu.when(deletable, |menu| {
                        menu.item(
                            PopupMenuItem::new("Delete…").on_click(move |_, window, cx| {
                                let _ = delete
                                    .update(cx, |this, cx| this.delete(id.clone(), window, cx));
                            }),
                        )
                    })
                    .when(!written, |menu| {
                        let name = format!("Block {}…", comment.author.username);
                        menu.item(PopupMenuItem::new(name).on_click(move |_, window, cx| {
                            let _ = block.update(cx, |this, cx| this.block(&comment, window, cx));
                        }))
                    })
                })
        });
        v_flex()
            .id(id("comment"))
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Label::new(comment.author.username.clone())
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        Label::new(ago(comment.created_at, now_ms()))
                            .text_xs()
                            .text_color(theme.muted_foreground),
                    )
                    .child(div().flex_1())
                    .children(menu),
            )
            .child(Label::new(comment.text.clone()).text_sm())
            .test_support()
            .into_any_element()
    }
}

impl Render for Comments {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let content = v_flex().w_full().max_w(px(TEXT_WIDTH + 32.)).p_4().gap_5();
        let content = match &self.state {
            State::Loading => content.child(Label::new("Loading…").text_sm().text_color(muted)),
            State::Failed(e) => content.child(
                h_flex()
                    .gap_3()
                    .child(Label::new(e.clone()).text_sm().text_color(muted))
                    .child(
                        Button::new("comments-retry")
                            .outline()
                            .small()
                            .label("Try again")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state = State::Loading;
                                this.reload(cx);
                                cx.notify();
                            })),
                    ),
            ),
            State::Loaded => {
                let rows: Vec<AnyElement> = (self.list.iter())
                    .map(|c| self.render_comment(c, cx))
                    .collect();
                content
                    .child(self.render_box(cx))
                    .when(rows.is_empty(), |content| {
                        content.child(Label::new("No comments yet.").text_sm().text_color(muted))
                    })
                    .children(rows)
                    .when(self.before.is_some(), |content| {
                        content.child(
                            h_flex().child(
                                Button::new("comments-older")
                                    .outline()
                                    .small()
                                    .label("Show older comments")
                                    .loading(self.older.is_some())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.show_older(window, cx)
                                    })),
                            ),
                        )
                    })
            }
        };
        div()
            .id("deck-comments")
            .size_full()
            .overflow_y_scroll()
            .child(content)
    }
}

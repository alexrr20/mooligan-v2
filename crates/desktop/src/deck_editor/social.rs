//! A deck among other people: who can see it, how many looked at it and liked
//! it, and what they wrote ([`super::comments`]). None of it shows while signed
//! out.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, IntoElement, ParentElement as _, Styled as _,
    Window, px,
};
use scrollrack_core::decks::Deck;
use scrollrack_core::sync::protocol::{DeckStats, ErrorCode, PublicDeck};

use super::comments::{Comments, CommentsEvent};
use super::{DeckEditor, EditorEvent, Origin, Pane, Preview, State};
use crate::deck_stats::{self, GLOBE, HEART, HEART_FILLED, LOCK};
use crate::dialogs;
use crate::friends_view::lost;
use crate::ui;
use crate::username_dialog;

/// How someone else's public deck is doing, the user's like included.
pub(super) struct Standing {
    pub(super) stats: DeckStats,
    liked: bool,
    /// The server is being told.
    telling: bool,
}

impl Standing {
    pub(super) fn of(deck: &PublicDeck) -> Self {
        Standing {
            stats: deck.stats,
            liked: deck.liked,
            telling: false,
        }
    }
}

impl Preview {
    /// Someone's public deck.
    pub fn public(deck: PublicDeck) -> Self {
        let deck = Arc::new(deck);
        let (shown, missing, saved) = (deck.clone(), deck.clone(), deck.clone());
        Preview {
            load: Arc::new(move |user, market| user.preview_public(&shown, market)),
            missing: Arc::new(move |user, market| user.missing_from_public(&missing, market)),
            save: Arc::new(move |user, ()| user.save_public(&saved)),
            origin: Origin::Person(deck),
        }
    }
}

impl DeckEditor {
    /// The public deck shown, if it's someone else's.
    pub(super) fn someones(&self) -> Option<&Arc<PublicDeck>> {
        match &self.preview.as_ref()?.origin {
            Origin::Person(deck) => Some(deck),
            Origin::Site { .. } => None,
        }
    }

    /// Someone else's public deck that's shown, by its owner and id, and how it's
    /// doing by now.
    pub fn standing(&self) -> Option<(&str, &str, DeckStats)> {
        let (deck, standing) = (self.someones()?, self.standing.as_ref()?);
        Some((&deck.owner.id, &deck.deck.id, standing.stats))
    }

    /// How a public deck is doing, if that's known.
    pub(super) fn stats(&self, deck: &Deck, cx: &App) -> Option<DeckStats> {
        if let Some(standing) = &self.standing {
            return Some(standing.stats);
        }
        let snapshot = self.friends.read(cx).snapshot()?;
        let known = snapshot.decks.get(&deck.id).copied();
        known.filter(|_| deck.public && self.editable())
    }

    /// Whether people can comment on the deck.
    fn has_comments(&self, cx: &App) -> bool {
        self.friends.read(cx).signed_in()
            && match &self.state {
                _ if self.someones().is_some() => true,
                State::Loaded(page) => self.editable() && page.list.deck.public,
                _ => false,
            }
    }

    pub(super) fn panes(&self, cx: &App) -> &'static [Pane] {
        match self.has_comments(cx) {
            true => &Pane::ALL,
            false => &Pane::ALL[..Pane::ALL.len() - 1],
        }
    }

    /// The one that shows: a deck that's made private has no comments to look
    /// at any more.
    pub(super) fn shown_pane(&self, cx: &App) -> Pane {
        match self.pane {
            Pane::Comments if !self.has_comments(cx) => Pane::Cards,
            pane => pane,
        }
    }

    /// Look at the comments, the latest ones.
    pub(super) fn open_comments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(comments) = &self.comments {
            comments.update(cx, |comments, cx| comments.reload(cx));
            return;
        }
        let (owner, deck) = match self.someones() {
            Some(deck) => (deck.owner.id.clone(), deck.deck.id.clone()),
            None => {
                let Some(me) = self.friends.read(cx).me() else {
                    return;
                };
                (me.to_string(), self.deck_id.clone())
            }
        };
        let friends = self.friends.clone();
        let comments = cx.new(|cx| Comments::new(friends, owner, deck, window, cx));
        cx.subscribe(&comments, |this, _, event, cx| {
            let count = |n: u64| match event {
                CommentsEvent::Added => n + 1,
                _ => n.saturating_sub(1),
            };
            match (event, &mut this.standing) {
                (CommentsEvent::Gone, _) => cx.emit(EditorEvent::Back),
                (_, Some(standing)) => standing.stats.comments = count(standing.stats.comments),
                // The numbers of the user's own come with their friends.
                (_, None) => this.friends.update(cx, |friends, cx| friends.refresh(cx)),
            }
            cx.notify();
        })
        .detach();
        self.comments = Some(comments);
    }

    #[cfg(test)]
    pub fn comments(&self) -> gpui_kit::Entity<Comments> {
        self.comments.clone().expect("the comments weren't opened")
    }

    /// Like the deck, or no longer. Shown at once, and taken back if it doesn't
    /// work.
    fn toggle_like(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(deck) = self.someones().cloned() else {
            return;
        };
        let Some(standing) = self.standing.as_mut().filter(|s| !s.telling) else {
            return;
        };
        let (like, before) = (!standing.liked, standing.stats.likes);
        standing.telling = true;
        standing.liked = like;
        standing.stats.likes = match like {
            true => before + 1,
            false => before.saturating_sub(1),
        };
        let ask = self.friends.update(cx, |friends, cx| {
            friends.ask(
                move |server| server.like_deck(&deck.owner.id, &deck.deck.id, like),
                cx,
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = ask.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(standing) = &mut this.standing else {
                    return;
                };
                standing.telling = false;
                match result {
                    Ok(stats) => standing.stats = stats,
                    Err(e) => {
                        standing.liked = !like;
                        standing.stats.likes = before;
                        if !lost(&e) {
                            let why = match e.code {
                                Some(ErrorCode::NotFound) => {
                                    "This deck isn't public any more.".into()
                                }
                                _ => e.message,
                            };
                            ui::notify_error(why, window, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_like(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let standing = self.standing.as_ref()?;
        let theme = cx.theme();
        let (data, color, label) = match standing.liked {
            true => (HEART_FILLED, theme.red, "You like this deck"),
            false => (HEART, theme.foreground, "Like this deck"),
        };
        Some(
            Button::new("deck-like")
                .ghost()
                .small()
                .child(
                    h_flex()
                        .gap(px(5.))
                        .child(deck_stats::icon(data, color))
                        .child(Label::new(ui::count(standing.stats.likes))),
                )
                .accessibility_label(label)
                .tooltip(label)
                .on_click(cx.listener(|this, _, window, cx| this.toggle_like(window, cx)))
                .into_any_element(),
        )
    }

    /// Who can see the user's deck, to change it.
    pub(super) fn render_visibility(
        &self,
        deck: &Deck,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.friends.read(cx).signed_in() {
            return None;
        }
        let this = cx.entity().downgrade();
        let public = deck.public;
        let (data, label) = match public {
            true => (GLOBE, "Public"),
            false => (LOCK, "Private"),
        };
        Some(
            Button::new("deck-visibility")
                .ghost()
                .small()
                .child(
                    h_flex()
                        .gap(px(5.))
                        .child(deck_stats::icon(data, cx.theme().foreground))
                        .child(Label::new(label)),
                )
                .accessibility_label(format!("{label}: who can see this deck"))
                .dropdown_menu(move |menu, _, _| {
                    let item = |label: &'static str, to: bool| {
                        let this = this.clone();
                        PopupMenuItem::new(label).checked(public == to).on_click(
                            move |_, window, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    if public != to {
                                        this.set_public(to, window, cx);
                                    }
                                });
                            },
                        )
                    };
                    menu.item(item("Private: only you can see it", false))
                        .item(item("Public: everyone with an account can see it", true))
                })
                .into_any_element(),
        )
    }

    /// Make the deck public, once it's clear what that means, or private.
    pub(crate) fn set_public(&mut self, public: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !public {
            self.write(window, cx, |user, deck| user.set_deck_public(deck, false));
            return;
        }
        let friends = self.friends.read(cx);
        if friends.snapshot().is_none() {
            // Whether there's a username isn't known here before that.
            self.friends.update(cx, |friends, cx| friends.refresh(cx));
            ui::notify_error(
                "The account server hasn't answered yet. Try again in a moment.",
                window,
                cx,
            );
            return;
        }
        if friends.username().is_some() {
            self.confirm_public(window, cx);
            return;
        }
        let this = cx.entity().downgrade();
        username_dialog::open(
            self.friends.clone(),
            "",
            window,
            cx,
            Rc::new(move |window, cx| {
                let _ = this.update(cx, |this, cx| this.confirm_public(window, cx));
            }),
        );
    }

    fn confirm_public(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Loaded(page) = &self.state else {
            return;
        };
        let name = self.friends.read(cx).username().unwrap_or_default();
        let this = cx.entity().downgrade();
        dialogs::propose(
            format!("Make “{}” public?", page.list.deck.name),
            format!(
                "Everyone with an account will see its cards and its primer, as a deck by {name}, \
                 and can like it and comment on it. You can make it private again at any time."
            ),
            "Make public",
            window,
            cx,
            move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.write(window, cx, |user, deck| user.set_deck_public(deck, true));
                });
            },
        );
    }
}

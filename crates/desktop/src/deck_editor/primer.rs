//! The deck's primer: Markdown to read, or to write.

use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, IconName, Sizable as _, v_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    div, px, relative,
};
use scrollrack_core::sync::protocol::MAX_DECK_DESCRIPTION;

use super::{DeckEditor, State};
use crate::card_detail::Listed;
use crate::dialogs;
use crate::ui;
use crate::user_data::{DeckPage, Revision, run_in, write_in};

/// The widest the text gets, to stay readable.
pub(super) const TEXT_WIDTH: f32 = 720.;

const EXAMPLE: &str = "How does the deck win? What's a good opening hand?\n\n\
    ## Mulligans\n\nKeep two lands and a [[Llanowar Elves]].";

/// The primer while it's being written.
pub(super) struct Draft {
    text: Entity<TextareaState>,
    /// What it was before.
    before: String,
    /// Being written to the database.
    saving: bool,
    /// Written: shown until the deck is loaded again.
    pub(super) saved: bool,
}

impl Draft {
    fn text(&self, cx: &App) -> String {
        self.text.read(cx).value().to_string()
    }

    /// The new text, if it's another one. Writing the same one back could undo
    /// a change that came in from another device.
    fn change(&self, cx: &App) -> Option<String> {
        Some(self.text(cx)).filter(|text| !self.saving && *text != self.before)
    }
}

impl DeckEditor {
    pub(super) fn edit_primer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Loaded(page) = &self.state else {
            return;
        };
        let before = page.list.deck.description.clone();
        let start = page.primer_draft.clone().unwrap_or(before.clone());
        let text = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx).placeholder(EXAMPLE);
            state.set_value(start, window, cx);
            state
        });
        // For the count of characters.
        cx.observe(&text, |_, _, cx| cx.notify()).detach();
        text.update(cx, |text, cx| text.focus(window, cx));
        self.draft = Some(Draft {
            text,
            before,
            saving: false,
            saved: false,
        });
        cx.notify();
    }

    fn save_primer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &mut self.draft else {
            return;
        };
        let Some(text) = draft.change(cx) else {
            self.close_draft(window, cx);
            return;
        };
        draft.saving = true;
        let (user, deck) = (self.user.clone(), self.deck_id.clone());
        write_in(
            window,
            cx,
            Revision::decks_changed,
            move || user.set_primer(&deck, &text),
            |this, result, window, cx| {
                if let Some(draft) = this.draft.as_mut().filter(|d| d.saving) {
                    draft.saved = result.is_ok();
                    draft.saving = draft.saved;
                }
                if let Err(e) = result {
                    ui::notify_error(e, window, cx);
                    cx.notify();
                }
            },
        );
        cx.notify();
    }

    /// Stop writing without saving, and forget what was kept of it.
    fn close_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.draft = None;
        if let State::Loaded(page) = &self.state
            && page.primer_draft.is_some()
        {
            self.write(window, cx, |user, deck| user.set_primer_draft(deck, None));
        }
        cx.notify();
    }

    fn discard_primer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let changed = (self.draft.as_ref()).is_some_and(|draft| draft.change(cx).is_some());
        if !changed {
            self.close_draft(window, cx);
            return;
        }
        let this = cx.entity().downgrade();
        dialogs::confirm(
            "Discard your changes?".to_string(),
            "The primer stays as it was before you edited it.",
            "Discard",
            window,
            cx,
            move |window, cx| {
                let _ = this.update(cx, |this, cx| this.close_draft(window, cx));
            },
        );
    }

    /// Save what's being written when the deck is left. Right here: there may
    /// be no later, if the app is quitting. One that's too long would reach other
    /// devices cut short, so it's only kept to go on with.
    pub(super) fn keep_draft(&mut self, cx: &mut App) {
        let Some(draft) = self.draft.take().filter(|draft| !draft.saving) else {
            return;
        };
        let kept = matches!(&self.state, State::Loaded(page) if page.primer_draft.is_some());
        let saved = match draft.change(cx) {
            Some(text) if text.chars().count() > MAX_DECK_DESCRIPTION => {
                self.user.set_primer_draft(&self.deck_id, Some(&text))
            }
            Some(text) => self.user.set_primer(&self.deck_id, &text),
            // Back to what it was: nothing to go on with.
            None if kept => self.user.set_primer_draft(&self.deck_id, None),
            None => return,
        };
        match saved {
            Ok(()) => Revision::decks_changed(cx),
            Err(e) => eprintln!("can't save the primer: {e}"),
        }
    }

    /// The buttons that go with the primer, for the toolbar.
    pub(super) fn render_primer_actions(
        &self,
        page: &DeckPage,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(draft) = &self.draft else {
            // There's one in the middle of the page otherwise.
            let written = !page.list.deck.description.trim().is_empty();
            let label = edit_label(page, "Edit");
            let edit = written.then(|| {
                Button::new("primer-edit")
                    .ghost()
                    .small()
                    .label(label)
                    .on_click(cx.listener(|this, _, window, cx| this.edit_primer(window, cx)))
                    .into_any_element()
            });
            return edit.into_iter().collect();
        };
        let length = draft.text(cx).chars().count();
        let too_long = length > MAX_DECK_DESCRIPTION;
        let theme = cx.theme();
        let count = (length > MAX_DECK_DESCRIPTION * 9 / 10).then(|| {
            div()
                .text_xs()
                .text_color(match too_long {
                    true => theme.danger,
                    false => theme.muted_foreground,
                })
                .child(format!(
                    "{} of {} characters",
                    ui::count(length as u64),
                    ui::count(MAX_DECK_DESCRIPTION as u64)
                ))
                .into_any_element()
        });
        let cancel = Button::new("primer-cancel")
            .ghost()
            .small()
            .label("Cancel")
            .disabled(draft.saving)
            .on_click(cx.listener(|this, _, window, cx| this.discard_primer(window, cx)));
        let save = Button::new("primer-save")
            .primary()
            .small()
            .label("Save")
            .disabled(too_long || draft.saving)
            .on_click(cx.listener(|this, _, window, cx| this.save_primer(window, cx)));
        (count.into_iter())
            .chain([cancel.into_any_element(), save.into_any_element()])
            .collect()
    }

    pub(super) fn render_primer(&self, page: &Rc<DeckPage>, cx: &mut Context<Self>) -> AnyElement {
        if let Some(draft) = &self.draft {
            return v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .p_4()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .max_w(px(TEXT_WIDTH))
                        .child(Textarea::new(&draft.text).h(relative(1.))),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Markdown works. Put a card's name in [[double brackets]] to link to it."),
                )
                .into_any_element();
        }
        if page.list.deck.description.trim().is_empty() && !self.editable() {
            return super::empty("No primer", "Whoever made the deck didn't write one.", cx)
                .into_any_element();
        }
        if page.list.deck.description.trim().is_empty() {
            return super::empty(
                "No primer yet",
                "Write down how the deck works: its plan, what to keep, how to sideboard.",
                cx,
            )
            .child(
                Button::new("primer-write")
                    .outline()
                    .small()
                    .icon(IconName::Plus)
                    .label(edit_label(page, "Write a primer"))
                    .on_click(cx.listener(|this, _, window, cx| this.edit_primer(window, cx))),
            )
            .into_any_element();
        }
        let this = cx.entity().downgrade();
        let text = TextView::markdown("primer-text", page.primer.markdown.clone())
            .selectable(true)
            .on_link_click(move |link, _, window, cx| {
                let _ = this.update(cx, |this, cx| this.follow_link(link, window, cx));
            });
        div()
            .id("deck-primer")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .child(div().w_full().max_w(px(TEXT_WIDTH + 32.)).p_4().child(text))
            .test_support()
            .into_any_element()
    }

    /// Open the card a link in the primer is for, or its web page.
    pub(crate) fn follow_link(&mut self, link: &str, window: &mut Window, cx: &mut Context<Self>) {
        let State::Loaded(page) = &self.state else {
            return;
        };
        let Some(name) = page.primer.card(link) else {
            if link.starts_with("https://") || link.starts_with("http://") {
                cx.open_url(link);
            }
            return;
        };
        let (user, name) = (self.user.clone(), name.to_string());
        let cards = page.list.cards.clone();
        run_in(
            window,
            cx,
            move || {
                let found = user.primer_card(&cards, &name)?;
                let found = found.ok_or_else(|| format!("There's no card called “{name}”"))?;
                // Or the one it stands in for, if that has left the catalog.
                let slot = (cards.iter().find(|c| c.card_id == found)).or_else(|| {
                    (cards.iter()).find(|c| c.card.as_ref().is_some_and(|c| c.id == found))
                });
                Ok((slot.map(|c| c.slot()), found))
            },
            |this, result: Result<_, String>, window, cx| match result {
                Ok((slot, card_id)) => {
                    let card = match slot {
                        Some(slot) => Listed {
                            card_id,
                            ..this.as_listed(slot)
                        },
                        None => Listed::new(card_id),
                    };
                    this.open_card(card, cx)
                }
                Err(e) => ui::notify_error(e, window, cx),
            },
        )
        .detach();
    }
}

/// For the button to edit the primer: `usual`, unless there's a draft.
fn edit_label(page: &DeckPage, usual: &'static str) -> &'static str {
    match page.primer_draft {
        Some(_) => "Continue draft",
        None => usual,
    }
}

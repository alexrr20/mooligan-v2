//! Changing the deck's categories: those of a card, and what they're called.
//! [`super::cards`] groups by them.

use gpui_kit::component::IconName;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::{AnyElement, Context, ElementId, IntoElement as _, Window};
use scrollrack_core::category;
use scrollrack_core::decks::DeckCard;

use super::{DeckEditor, State};
use crate::categories::Change;
use crate::dialogs;
use crate::ui;

impl DeckEditor {
    pub(super) fn change_categories(
        &mut self,
        card: &DeckCard,
        change: Change,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let oracle_id = card.oracle_id.clone();
        self.write(window, cx, move |user, deck| {
            change.save(user, deck, &oracle_id)
        });
    }

    /// Beside a category's title, what can be done with it. `None` in a deck
    /// that can't be changed.
    pub(super) fn render_category_menu(
        &self,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let this = cx.entity().downgrade();
        let id = ElementId::Name(format!("category-{name}").into());
        let name = name.to_string();
        let menu = ui::icon_button(id, IconName::Ellipsis).dropdown_menu(move |menu, _, _| {
            let item = |label: &'static str,
                        action: fn(
                &mut DeckEditor,
                &str,
                &mut Window,
                &mut Context<DeckEditor>,
            )| {
                let (this, name) = (this.clone(), name.clone());
                PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| action(this, &name, window, cx));
                })
            };
            menu.item(item("Rename…", Self::rename_category))
                .item(item("Delete…", Self::delete_category))
        });
        self.editable().then(|| menu.into_any_element())
    }

    /// Ask what else to call a category.
    fn rename_category(&mut self, from: &str, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let from = from.to_string();
        dialogs::open_name_dialog(
            "Rename category",
            "Rename",
            &from.clone(),
            None,
            window,
            cx,
            move |to, _, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    match this.category_called(&from, &to) {
                        Some(other) => this.merge_category(&from, &other, window, cx),
                        None => this.save_category_name(&from, to, window, cx),
                    };
                });
            },
        );
    }

    /// The deck's category that has the name `to`, if it isn't the one that's
    /// called `from` now.
    fn category_called(&self, from: &str, to: &str) -> Option<String> {
        let State::Loaded(page) = &self.state else {
            return None;
        };
        let to = category::key(&category::name(to)?);
        (page.categories.deck.iter())
            .find(|name| category::key(name) == to && to != category::key(from))
            .cloned()
    }

    /// Put a category's cards in another one, after asking: there's no telling
    /// them apart again.
    fn merge_category(
        &mut self,
        from: &str,
        into: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        let (from, into) = (from.to_string(), into.to_string());
        dialogs::propose(
            format!("Merge “{from}” into “{into}”?"),
            format!(
                "This deck already has a category called “{into}”. The cards in “{from}” will \
                 be in that one instead."
            ),
            "Merge",
            window,
            cx,
            move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.save_category_name(&from, into.clone(), window, cx)
                });
            },
        );
    }

    fn save_category_name(
        &mut self,
        from: &str,
        to: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let from = from.to_string();
        self.write(window, cx, move |user, deck| {
            user.rename_category(deck, &from, &to)
        });
    }

    fn delete_category(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let name = name.to_string();
        dialogs::confirm(
            format!("Delete “{name}”?"),
            "Its cards stay in the deck, without this category.",
            "Delete",
            window,
            cx,
            move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    let name = name.clone();
                    this.write(window, cx, move |user, deck| {
                        user.delete_category(deck, &name)
                    });
                });
            },
        );
    }
}

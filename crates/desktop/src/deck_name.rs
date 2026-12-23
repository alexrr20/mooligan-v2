//! A deck's name being edited right where it's shown.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use gpui_kit::{
    App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Rems, Render, Styled as _,
    Subscription, TestSupportExt as _, Window, div, px,
};

use crate::ui;
use crate::user_data::{Revision, UserData, write_in};

/// GPUI's line height, for the text to stay where it was.
const LINE_HEIGHT: f32 = 1.618;

enum Step {
    Typing,
    /// Being written to the database.
    Saving(String),
    /// Written: shown until the deck is loaded again.
    Saved(String),
    /// Cancelled, or not saved.
    Closed,
}

/// Renames a deck. Enter saves the name, and so does going elsewhere; Escape
/// doesn't. [`DismissEvent`] when the name stays what it was.
pub struct DeckNameEdit {
    user: UserData,
    deck_id: String,
    input: Entity<InputState>,
    /// The name before.
    before: String,
    step: Step,
    text_size: Rems,
    _subscriptions: [Subscription; 3],
}

impl EventEmitter<DismissEvent> for DeckNameEdit {}

impl DeckNameEdit {
    /// Takes the focus, with the whole name selected.
    pub fn new(
        user: UserData,
        deck_id: &str,
        name: &str,
        text_size: Rems,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("Name");
            state.set_value(name.to_string(), window, cx);
            state.focus(window, cx);
            state.select_all(window, cx);
            state
        });
        let subscriptions = [
            cx.subscribe_in(&input, window, |this: &mut Self, _, event, window, cx| {
                match event {
                    InputEvent::PressEnter { .. } => this.save(window, cx),
                    // Looking at another app isn't being done with it.
                    InputEvent::Blur if window.is_window_active() => this.save(window, cx),
                    _ => {}
                }
            }),
            cx.on_release(|this, cx| this.keep(cx)),
            cx.on_app_quit(|this, cx| {
                this.keep(cx);
                async {}
            }),
        ];
        Self {
            user,
            deck_id: deck_id.to_string(),
            input,
            before: name.to_string(),
            step: Step::Typing,
            text_size,
            _subscriptions: subscriptions,
        }
    }

    pub fn deck_id(&self) -> &str {
        &self.deck_id
    }

    /// Whether loading the deck again shows the new name.
    pub fn is_saved(&self) -> bool {
        matches!(self.step, Step::Saved(_))
    }

    /// The new name, if it's another one. Writing the old one back could undo
    /// a rename that came in from another device.
    fn change(&self, cx: &App) -> Option<String> {
        let name = self.input.read(cx).value().trim().to_string();
        let typing = matches!(self.step, Step::Typing);
        (typing && !name.is_empty() && name != self.before).then_some(name)
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.change(cx) else {
            // Enter comes before the blur it leads to.
            if !matches!(self.step, Step::Saving(_) | Step::Saved(_)) {
                self.close(cx);
            }
            return;
        };
        self.step = Step::Saving(name.clone());
        let (user, deck) = (self.user.clone(), self.deck_id.clone());
        write_in(
            window,
            cx,
            Revision::decks_changed,
            move || user.rename_deck(&deck, &name),
            |this, result, window, cx| match result {
                Ok(deck) => this.step = Step::Saved(deck.name),
                Err(e) => {
                    ui::notify_error(e, window, cx);
                    this.close(cx);
                }
            },
        );
        cx.notify();
    }

    /// Leave the name as it was.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.step = Step::Closed;
        cx.emit(DismissEvent);
        cx.notify();
    }

    /// Save what's typed when the view goes away. Right here: there may be no
    /// later, if the app is quitting.
    fn keep(&mut self, cx: &mut App) {
        let Some(name) = self.change(cx) else {
            return;
        };
        self.step = Step::Closed;
        match self.user.rename_deck(&self.deck_id, &name) {
            Ok(_) => Revision::decks_changed(cx),
            Err(e) => eprintln!("can't rename the deck: {e}"),
        }
    }
}

impl Render for DeckNameEdit {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let line = self.text_size * LINE_HEIGHT;
        let name = match &self.step {
            Step::Typing => None,
            Step::Saving(name) | Step::Saved(name) => Some(name.clone()),
            Step::Closed => Some(self.before.clone()),
        };
        if let Some(name) = name {
            return div()
                .text_size(self.text_size)
                .font_weight(FontWeight::SEMIBOLD)
                .truncate()
                .child(name)
                .into_any_element();
        }
        let theme = cx.theme();
        div()
            .id("deck-rename")
            // The frame goes around the text, which doesn't move.
            .mx(px(-6.))
            .my(px(-1.))
            .px(px(5.))
            .border_1()
            .border_color(theme.ring)
            .rounded(theme.radius)
            .on_action(cx.listener(|this, _: &Escape, _, cx| this.close(cx)))
            .on_mouse_down_out(cx.listener(|this, _, window, cx| this.save(window, cx)))
            .child(
                Input::new(&self.input)
                    .appearance(false)
                    .aria_label("Deck name")
                    .p_0()
                    // `h` is for text areas.
                    .min_h(line)
                    .max_h(line)
                    .line_height(line)
                    .text_size(self.text_size)
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .test_support()
            .into_any_element()
    }
}

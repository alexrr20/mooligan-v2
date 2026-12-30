//! The art behind the header: picking it, and dragging it to the part that
//! should show.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Corners, DispatchPhase, Div, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement as _, Pixels, Styled as _, TestSupportExt as _, Window, canvas, div,
    linear_color_stop, linear_gradient, px, relative,
};
use scrollrack_core::decks::MAX_BANNER_POSITION;

use super::{DeckEditor, State};
use crate::art_picker::{self, Purpose, art_banner};
use crate::ui;
use crate::user_data::{DeckPage, Revision, write_in};

/// The widest it gets: the wider, the less there's of the art's height.
const WIDTH: f32 = 620.;
/// Where it is in its art unless that was changed, see [`art_banner`].
const FOCUS: f32 = 0.06;
/// Narrower than this, the page has no room to say how it's moved.
const HINT_MIN_WIDTH: f32 = 760.;
/// How far an arrow key moves it, of the whole way.
const STEP: f32 = 0.05;

/// The banner being moved.
pub(super) struct Reposition {
    /// Where it is in its art, `None` for the usual.
    focus: Option<f32>,
    /// What it was before.
    before: Option<f32>,
    /// Where the pointer took hold of it, and where it was in its art then.
    grab: Option<(Pixels, f32)>,
    /// How far it can go, as last painted.
    travel: Rc<Cell<Pixels>>,
    /// Takes the keys. Each time the banner is moved it's another one.
    keys: FocusHandle,
    /// Being written to the database.
    saving: bool,
    /// Written: shown until the deck is loaded again.
    pub(super) saved: bool,
}

impl Reposition {
    fn focus(&self) -> f32 {
        self.focus.unwrap_or(FOCUS)
    }

    fn move_to(&mut self, focus: f32) {
        self.focus = Some(focus.clamp(0., 1.));
    }

    fn drag_to(&mut self, pointer: Pixels) {
        let travel = self.travel.get();
        if let Some((from, focus)) = self.grab
            && travel > px(0.)
        {
            self.move_to(dragged(focus, pointer - from, travel));
        }
    }
}

/// The art goes along with the pointer: down shows more of its top.
fn dragged(focus: f32, by: Pixels, travel: Pixels) -> f32 {
    focus - by / travel
}

/// As the database has it.
fn position(focus: f32) -> i64 {
    (focus * MAX_BANNER_POSITION as f32).round() as i64
}

fn saved_focus(page: &DeckPage) -> Option<f32> {
    let position = page.list.deck.banner_position?;
    Some(position as f32 / MAX_BANNER_POSITION as f32)
}

/// Where the banner is, behind the header.
fn frame() -> Div {
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .right_0()
        .w(relative(0.5))
        .max_w(px(WIDTH))
}

impl DeckEditor {
    /// Pick the art behind the header.
    pub(crate) fn choose_banner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Loaded(page) = &self.state else {
            return;
        };
        self.moving_banner = None;
        let this = cx.entity().downgrade();
        art_picker::open(
            self.user.clone(),
            Purpose::Deck(self.deck_id.clone()),
            page.list.deck.banner_card_id.clone(),
            self.decoded.clone(),
            window,
            cx,
            move |card_id, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.write(window, cx, move |user, deck| {
                        user.set_deck_banner(deck, card_id)
                    })
                });
            },
        );
    }

    /// Let the art be dragged to the part that should show.
    pub(crate) fn move_banner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Loaded(page) = &self.state else {
            return;
        };
        if page.banner.is_none() {
            return;
        }
        let focus = saved_focus(page);
        let keys = cx.focus_handle();
        keys.focus(window, cx);
        self.moving_banner = Some(Reposition {
            focus,
            before: focus,
            grab: None,
            travel: Rc::default(),
            keys,
            saving: false,
            saved: false,
        });
        cx.notify();
    }

    fn save_banner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(moving) = &mut self.moving_banner else {
            return;
        };
        if moving.saving {
            return;
        }
        let to = moving.focus.map(position);
        if to == moving.before.map(position) {
            return self.leave_banner(cx);
        }
        moving.grab = None;
        moving.saving = true;
        let keys = moving.keys.clone();
        let (user, deck) = (self.user.clone(), self.deck_id.clone());
        write_in(
            window,
            cx,
            Revision::decks_changed,
            move || user.set_banner_position(&deck, to),
            move |this, result, window, cx| {
                // Unless it was cancelled and begun again.
                if let Some(moving) = this.moving_banner.as_mut().filter(|m| m.keys == keys) {
                    moving.saved = result.is_ok();
                    moving.saving = moving.saved;
                }
                if let Err(e) = result {
                    ui::notify_error(e, window, cx);
                    cx.notify();
                }
            },
        );
        cx.notify();
    }

    /// Back to how it was.
    fn leave_banner(&mut self, cx: &mut Context<Self>) {
        self.moving_banner = None;
        cx.notify();
    }

    /// Change where the banner is, unless that's being saved.
    fn update_banner(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Reposition)) {
        if let Some(moving) = self.moving_banner.as_mut().filter(|m| !m.saving) {
            change(moving);
            cx.notify();
        }
    }

    fn on_banner_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "up" => self.update_banner(cx, |m| m.move_to(m.focus() - STEP)),
            "down" => self.update_banner(cx, |m| m.move_to(m.focus() + STEP)),
            "enter" => self.save_banner(window, cx),
            "escape" => self.leave_banner(cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Art behind the header, up to the page's right edge. It fades out to the
    /// left, for what's written there, and to the bottom, down to nothing where
    /// the toolbar begins.
    pub(super) fn render_banner(
        &self,
        page: &DeckPage,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let art = page.banner.as_ref()?;
        let moving = self.moving_banner.as_ref();
        let focus = match moving {
            Some(moving) => moving.focus(),
            None => saved_focus(page).unwrap_or(FOCUS),
        };
        let travel = moving.map(|m| m.travel.clone());
        let square = Corners::default();
        let image = art_banner(art, focus, square, travel, &self.images, &self.decoded, cx)?;
        let background = cx.theme().background;
        let veil = |angle: f32, from: f32| {
            div().absolute().top_0().bottom_0().bg(linear_gradient(
                angle,
                linear_color_stop(background.opacity(from), 0.),
                linear_color_stop(background.opacity(0.), 1.),
            ))
        };
        let banner = frame()
            .child(image)
            .child(div().absolute().inset_0().bg(background.opacity(0.25)))
            .child(veil(90., 1.).left_0().w(relative(0.45)))
            .child(veil(0., 1.).left_0().right_0());
        Some(banner.into_any_element())
    }

    /// Over the header while the banner is moved: what it's dragged by, and the
    /// buttons to finish.
    pub(super) fn render_reposition(
        &self,
        page: &DeckPage,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        page.banner.as_ref()?;
        let moving = self.moving_banner.as_ref()?;
        let dragging = moving.grab.is_some();
        let handle = div()
            .id("banner-handle")
            .absolute()
            .inset_0()
            .occlude()
            .track_focus(&moving.keys)
            .map(|s| match dragging {
                true => s.cursor_grabbing(),
                false => s.cursor_grab(),
            })
            .on_key_down(cx.listener(Self::on_banner_key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    let pointer = event.position.y;
                    this.update_banner(cx, |m| m.grab = Some((pointer, m.focus())));
                }),
            )
            .children(dragging.then(|| self.track_pointer(cx)))
            .test_support();
        let theme = cx.theme();
        let buttons =
            h_flex()
                .occlude()
                .flex_none()
                .p_1()
                .gap_1()
                .rounded(theme.radius_lg)
                .bg(theme.popover)
                .shadow_md()
                .when(self.width >= px(HINT_MIN_WIDTH), |s| {
                    s.child(
                        Label::new("Drag to reposition")
                            .px_2()
                            .text_xs()
                            .text_color(theme.muted_foreground),
                    )
                })
                .when(moving.focus.is_some(), |s| {
                    s.child(
                        Button::new("banner-reset")
                            .ghost()
                            .xsmall()
                            .label("Reset")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.update_banner(cx, |m| m.focus = None)
                            })),
                    )
                })
                .child(
                    Button::new("banner-cancel")
                        .ghost()
                        .xsmall()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| this.leave_banner(cx))),
                )
                .child(
                    Button::new("banner-save")
                        .primary()
                        .xsmall()
                        .label("Save")
                        .loading(moving.saving)
                        .on_click(cx.listener(|this, _, window, cx| this.save_banner(window, cx))),
                );
        let banner = frame().child(handle).child(
            h_flex()
                .absolute()
                .bottom_2()
                .left_0()
                .right_0()
                .justify_center()
                // Nothing in the way of seeing where it's going.
                .when(dragging, |s| s.invisible())
                .child(buttons),
        );
        Some(banner.into_any_element())
    }

    /// Follows the pointer wherever it goes until the button is up. Meanwhile
    /// nothing else hears of it.
    fn track_pointer(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.entity().downgrade();
        let paint = move |_, _, window: &mut Window, _: &mut gpui_kit::App| {
            let moved = this.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                let _ = moved.update(cx, |this, cx| {
                    this.update_banner(cx, |m| match event.dragging() {
                        true => m.drag_to(event.position.y),
                        // Let go outside the window.
                        false => m.grab = None,
                    })
                });
                cx.stop_propagation();
            });
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                    let _ = this.update(cx, |this, cx| this.update_banner(cx, |m| m.grab = None));
                }
            });
        };
        canvas(|_, _, _| (), paint).absolute().size_0()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_art_follows_the_pointer() {
        // 300 px of it are hidden: that far down is all the way to its top.
        assert_eq!(dragged(1., px(300.), px(300.)), 0.);
        assert_eq!(dragged(0.5, px(-75.), px(300.)), 0.75);
        assert_eq!(position(0.5), 500);
    }
}

//! A text box for a search query that shows its filters (`t:creature`) as
//! tags. The tags are only drawn over the text: the box's value stays the
//! whole query.
//!
//! A filter turns into a tag once the cursor leaves it: after a space, on
//! Enter, or when the box loses focus. Clicking a tag turns it back into text
//! to edit; its × or a backspace removes it.
//!
//! A new tag grows out of its text, and one closed with its × shrinks away.
//! What the keyboard removes goes at once. The timing is kept in the tokens'
//! ids ([`Motion`]), which follow a tag as the text around it changes; an
//! element's own animation would play again whenever a tag moves.

use std::ops::Range;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use gpui_kit::component::input::{
    InlineToken, InlineTokenSpan, Input, InputContent, InputEvent, InputState,
};
use gpui_kit::component::{ActiveTheme as _, IconName};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Hsla, InteractiveElement as _, MouseButton,
    ParentElement as _, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window, div, px,
};
use scrollrack_core::search::tags::{self, Kind};

use crate::ui;

const ENTER: Duration = Duration::from_millis(160);
const LEAVE: Duration = Duration::from_millis(120);

/// What a tag is doing, written in its token's id.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Motion {
    Still,
    /// Appeared at this time ([`clock`]).
    Entered(i64),
    /// Closed at this time, when it was this wide.
    Leaving(i64, f32),
}

impl Motion {
    fn id(self) -> String {
        match self {
            Motion::Still => "still".into(),
            Motion::Entered(at) => format!("in {at}"),
            Motion::Leaving(at, width) => format!("out {at} {width}"),
        }
    }

    fn of(token: &InlineToken) -> Motion {
        let mut parts = token.id().split(' ');
        let kind = parts.next();
        let at = parts.next().and_then(|at| at.parse().ok());
        let width = parts.next().and_then(|width| width.parse().ok());
        match (kind, at, width) {
            (Some("in"), Some(at), _) => Motion::Entered(at),
            (Some("out"), Some(at), Some(width)) => Motion::Leaving(at, width),
            _ => Motion::Still,
        }
    }

    /// How much of the tag is there, from 0 to 1, and whether that's still
    /// changing.
    fn shown(self, now: i64) -> (f32, bool) {
        let progress =
            |at: i64, time: Duration| ((now - at) as f32 / time.as_millis() as f32).clamp(0., 1.);
        // Fast first, settling slowly.
        let ease = |t: f32| 1. - (1. - t).powi(3);
        match self {
            Motion::Still => (1., false),
            Motion::Entered(at) => {
                let t = progress(at, ENTER);
                (ease(t), t < 1.)
            }
            Motion::Leaving(at, _) => {
                let t = progress(at, LEAVE);
                (1. - ease(t), t < 1.)
            }
        }
    }
}

/// The time in milliseconds, from some moment on.
fn clock(cx: &App) -> i64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    let now = cx.background_executor().now();
    match now.checked_duration_since(*START) {
        Some(after) => after.as_millis() as i64,
        None => -(START.duration_since(now).as_millis() as i64),
    }
}

/// The color of a tag, by what it filters on.
fn color(kind: Kind, cx: &App) -> Hsla {
    let theme = cx.theme();
    match kind {
        Kind::Type => theme.green,
        // The theme has no pink; its magenta is a violet.
        Kind::Color => Hsla {
            h: 0.91,
            ..theme.magenta
        },
        Kind::Text => theme.blue,
        Kind::Number => theme.yellow,
        Kind::Printing => theme.cyan,
        Kind::Rule => theme.magenta,
        Kind::Other => theme.muted_foreground,
    }
}

/// The state of a [`query_box`].
pub fn state(
    placeholder: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<InputState> {
    let placeholder = placeholder.into();
    let state = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
    // Lasts as long as the state does.
    window
        .subscribe(&state, cx, |state, event: &InputEvent, _, cx| {
            let typing = match event {
                InputEvent::Change => true,
                InputEvent::PressEnter { .. } | InputEvent::Blur => false,
                InputEvent::Focus => return,
            };
            state.update(cx, |state, cx| tag(state, typing, cx));
        })
        .detach();
    state
}

/// Replace the query, with all its filters as tags.
pub fn set_query(
    state: &mut InputState,
    query: &str,
    window: &mut Window,
    cx: &mut Context<InputState>,
) {
    let content = content(query, tags::tags(query), state.tokens(), clock(cx));
    state.set_value(content, window, cx);
}

/// The text box.
pub fn query_box(state: &Entity<InputState>) -> Input {
    let (dismissing, editing) = (state.downgrade(), state.downgrade());
    ui::text_box(state)
        .cleanable(true)
        .token(move |token, window, cx| {
            let theme = cx.theme();
            let label = token.token().label().clone();
            let range = token.range();
            let state = dismissing.clone();
            let motion = Motion::of(token.token());
            let (shown, moving) = motion.shown(clock(cx));
            if moving {
                window.request_animation_frame();
            }
            // A new tag starts as wide as its text, and makes room for the
            // rest. With less motion it only fades in.
            let grown = match motion {
                Motion::Entered(_) if !cx.reduce_motion() => shown,
                _ => 1.,
            };
            let color = color(tags::kind(&label), cx);
            let ink = ui::mix(theme.foreground.into(), color.into(), shown);
            let fill = if token.is_selected() {
                theme.selection
            } else {
                color.opacity(0.16 * shown)
            };
            let tag = div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4. * grown))
                .px(px(6. * grown))
                .h(token.line_height())
                .max_w(token.available_width())
                .rounded(theme.radius)
                .bg(fill)
                .text_color(ink)
                .child(
                    div()
                        .id("label")
                        .test_support()
                        .aria_label(label.clone())
                        .min_w_0()
                        .text_ellipsis()
                        .child(label.clone()),
                )
                .child(
                    div()
                        .id("dismiss")
                        .test_support()
                        .role(Role::Button)
                        .aria_label(format!("Remove {label}"))
                        .flex_shrink_0()
                        .w(px(12. * grown))
                        .overflow_hidden()
                        .text_color(color.opacity(0.7 * shown))
                        .hover(move |this| this.text_color(color))
                        .child(gpui_kit::component::Icon::new(IconName::Close).size(px(12.)))
                        // Or the press would also select the tag.
                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            let _ = state.update(cx, |state, cx| {
                                dismiss(state, range.clone(), window, cx);
                            });
                        }),
                );
            match motion {
                Motion::Leaving(_, width) => div()
                    .flex()
                    .w(px(width * shown))
                    .overflow_hidden()
                    .opacity(shown)
                    .child(tag.w(px(width))),
                _ => div().flex().child(tag),
            }
        })
        .on_token_click(move |event, window, cx| {
            if let Motion::Leaving(..) = Motion::of(event.token()) {
                return;
            }
            let _ = editing.update(cx, |state, cx| edit(state, event.range(), window, cx));
        })
}

/// Make tags of the filters in the text. While `typing`, not of the one the
/// cursor is at the end of, unless it's a tag already: there may be more to
/// come.
fn tag(state: &mut InputState, typing: bool, cx: &mut Context<InputState>) {
    let query = state.value();
    let selected = state.selected_range();
    let ranges = tags::tags(&query).into_iter().filter(|range| {
        let cut = |at: usize| range.start < at && at < range.end;
        !cut(selected.start)
            && !cut(selected.end)
            && (!typing
                || state.cursor() != range.end
                || state.tokens().iter().any(|t| t.range() == *range))
    });
    let content = content(&query, ranges.collect(), state.tokens(), clock(cx));
    // Fails while composing text (IME), which ends with another change.
    let _ = state.set_tokens(content, cx);
}

/// `query` with tags at `ranges`. Those that are among the `old` ones already
/// don't appear again, even if their value changed (`cmc=3` to `cmc=4`).
fn content(
    query: &str,
    ranges: Vec<Range<usize>>,
    old: &[InlineTokenSpan],
    now: i64,
) -> InputContent {
    let key = |tag: &str| tag.split([':', '=', '<', '>']).next().map(str::to_string);
    let mut old: Vec<&InlineToken> = old.iter().map(|t| t.token()).collect();
    let mut ids: Vec<Option<SharedString>> = vec![None; ranges.len()];
    for exact in [true, false] {
        for (range, id) in ranges.iter().zip(&mut ids) {
            let text = &query[range.clone()];
            let same = |t: &&InlineToken| {
                if exact {
                    t.text() == text
                } else {
                    key(t.text()) == key(text) && !matches!(Motion::of(t), Motion::Leaving(..))
                }
            };
            if id.is_none()
                && let Some(i) = old.iter().position(same)
            {
                *id = Some(old.remove(i).id().clone());
            }
        }
    }
    let mut content = InputContent::new(query);
    for (range, id) in ranges.into_iter().zip(ids) {
        let id = id.unwrap_or_else(|| Motion::Entered(now).id().into());
        let token = InlineToken::new(id, query[range.clone()].to_string());
        // What can't be a tag (a control character in it) stays text.
        if let Ok(with) = content.clone().with_token(range, token) {
            content = with;
        }
    }
    content
}

/// Give the tag at `range` another motion. Whether that worked.
fn set_motion(
    state: &mut InputState,
    range: &Range<usize>,
    motion: Motion,
    cx: &mut Context<InputState>,
) -> bool {
    let mut content = InputContent::new(state.value());
    for span in state.tokens() {
        let mut token = span.token().clone();
        if span.range() == *range {
            token = InlineToken::new(motion.id(), token.text().clone());
        }
        match content.with_token(span.range(), token) {
            Ok(with) => content = with,
            Err(_) => return false,
        }
    }
    state.set_tokens(content, cx).is_ok()
}

/// The range of the tag with this token id and text.
fn find(state: &InputState, id: &str, text: &str) -> Option<Range<usize>> {
    (state.tokens().iter())
        .find(|t| t.token().id() == id && t.token().text() == text)
        .map(|t| t.range())
}

/// Close the tag at `range`: it shrinks away, and then its text is removed.
fn dismiss(
    state: &mut InputState,
    range: Range<usize>,
    window: &mut Window,
    cx: &mut Context<InputState>,
) {
    let Some(token) = (state.tokens().iter())
        .find(|t| t.range() == range)
        .map(|t| t.token().clone())
    else {
        return;
    };
    if let Motion::Leaving(..) = Motion::of(&token) {
        return;
    }
    // To go on typing after the rest.
    let end = state.value().len();
    state.set_selected_range(end..end, cx);
    state.focus(window, cx);

    let width = state.range_to_bounds(&range).map(|b| b.size.width.as_f32());
    let leaving = Motion::Leaving(clock(cx), width.unwrap_or_default());
    if cx.reduce_motion() || width.is_none() || !set_motion(state, &range, leaving, cx) {
        remove(state, range, window, cx);
        return;
    }
    cx.spawn_in(window, async move |state, cx| {
        cx.background_executor().timer(LEAVE).await;
        let _ = state.update_in(cx, |state, window, cx| {
            // It may have moved, or be gone.
            let Some(range) = find(state, &leaving.id(), token.text()) else {
                return;
            };
            // Undoing this brings back the tag as it is now.
            set_motion(state, &range, Motion::Still, cx);
            remove(state, range, window, cx);
        });
    })
    .detach();
}

/// Remove the tag at `range`, as an edit that can be undone. The cursor stays
/// where it is in the rest.
fn remove(
    state: &mut InputState,
    range: Range<usize>,
    window: &mut Window,
    cx: &mut Context<InputState>,
) {
    let (removed, space) = tags::removal(&state.value(), range);
    let selected = state.selected_range();
    let moved = |at: usize| {
        if at >= removed.end {
            at - removed.len() + space.len()
        } else {
            at.min(removed.start)
        }
    };
    let after = moved(selected.start)..moved(selected.end);
    state.set_selected_range(removed, cx);
    state.replace(space, window, cx);
    state.set_selected_range(after, cx);
}

/// Turn the tag at `range` back into text, with the cursor at its end.
fn edit(
    state: &mut InputState,
    range: Range<usize>,
    window: &mut Window,
    cx: &mut Context<InputState>,
) {
    let others = (state.tokens().iter())
        .map(|t| t.range())
        .filter(|r| *r != range)
        .collect();
    let _ = state.set_tokens(
        content(&state.value(), others, state.tokens(), clock(cx)),
        cx,
    );
    state.set_selected_range(range.end..range.end, cx);
    state.focus(window, cx);
}

#[cfg(test)]
mod tests {
    use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
    use gpui_kit::{AnyWindowHandle, IntoElement, Render, TestAppContext, WindowOptions};

    use super::*;

    struct Page(Entity<InputState>);

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(div().id("box").test_support().child(query_box(&self.0)))
        }
    }

    struct Ui<'a> {
        cx: &'a mut TestAppContext,
        window: AnyWindowHandle,
        state: Entity<InputState>,
    }

    impl Ui<'_> {
        fn update(&mut self, f: impl FnOnce(&mut Window, &mut App)) {
            self.window
                .update(self.cx, |_, window, cx| f(window, cx))
                .unwrap();
            self.wait(0);
        }

        fn wait(&mut self, ms: u64) {
            self.cx.executor().advance_clock(Duration::from_millis(ms));
            self.cx.run_until_parked();
            self.window
                .update(self.cx, |_, window, cx| window.render_frame(cx))
                .unwrap();
        }

        fn input(&mut self, text: &str) {
            for c in text.chars() {
                self.update(|window, cx| window.input(&c.to_string(), cx));
            }
        }

        fn press(&mut self, key: &str) {
            self.update(|window, cx| window.press(key, cx));
        }

        fn click_label(&mut self, label: &str) {
            self.update(|window, cx| {
                let at = window.find_by_label(label).bounds().center();
                window.drag(at, at, cx);
            });
        }

        fn set(&mut self, query: &str) {
            let state = self.state.clone();
            self.update(|window, cx| state.update(cx, |s, cx| set_query(s, query, window, cx)));
        }

        fn query(&mut self) -> String {
            self.cx.update(|cx| self.state.read(cx).value().to_string())
        }

        fn tags(&mut self) -> Vec<String> {
            self.cx.update(|cx| {
                (self.state.read(cx).tokens().iter())
                    .map(|t| t.token().text().to_string())
                    .collect()
            })
        }
    }

    fn open(cx: &mut TestAppContext) -> Ui<'_> {
        cx.update(gpui_kit::init);
        let opening = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let state = state("Search", window, cx);
                state.update(cx, |state, cx| state.focus(window, cx));
                cx.new(|_| Page(state))
            })
        });
        cx.run_until_parked();
        let (window, page) = futures::FutureExt::now_or_never(opening).unwrap().unwrap();
        let state = cx.update(|cx| page.read(cx).0.clone());
        let mut ui = Ui { cx, window, state };
        ui.update(|_, _| {});
        ui
    }

    const NONE: [&str; 0] = [];

    #[gpui_kit::test]
    fn a_typed_filter_becomes_a_tag(cx: &mut TestAppContext) {
        let mut ui = open(cx);
        ui.input("bolt t:creature");
        assert_eq!(ui.tags(), NONE);
        ui.input(" ");
        assert_eq!(ui.tags(), ["t:creature"]);
        ui.input("c:r");
        assert_eq!(ui.tags(), ["t:creature"]);
        ui.press("enter");
        assert_eq!(ui.tags(), ["t:creature", "c:r"]);
        assert_eq!(ui.query(), "bolt t:creature c:r");
        // More of the same word.
        ui.input("g");
        assert_eq!(ui.tags(), ["t:creature"]);
        assert_eq!(ui.query(), "bolt t:creature c:rg");
    }

    #[gpui_kit::test]
    fn backspace_removes_a_tag(cx: &mut TestAppContext) {
        let mut ui = open(cx);
        ui.input("bolt t:creature ");
        ui.press("backspace");
        assert_eq!(ui.tags(), ["t:creature"]);
        ui.press("backspace");
        assert_eq!(ui.query(), "bolt ");
    }

    #[gpui_kit::test]
    fn the_cross_removes_a_tag(cx: &mut TestAppContext) {
        let mut ui = open(cx);
        ui.set("bolt t:creature c:r");
        // The × has no width until the tag has grown.
        ui.wait(200);
        ui.click_label("Remove t:creature");
        ui.wait(200);
        assert_eq!(ui.query(), "bolt c:r");
        assert_eq!(ui.tags(), ["c:r"]);
        // The cursor is after the rest.
        ui.input(" x");
        assert_eq!(ui.query(), "bolt c:r x");
        ui.press("backspace");
        ui.press("backspace");
        ui.press("secondary-z");
        ui.press("secondary-z");
        ui.press("secondary-z");
        assert_eq!(ui.query(), "bolt t:creature c:r");
        assert_eq!(ui.tags(), ["t:creature", "c:r"]);
    }

    #[gpui_kit::test]
    fn removing_a_tag_keeps_words_apart(cx: &mut TestAppContext) {
        let mut ui = open(cx);
        ui.set("bolt(t:elf)ice");
        ui.wait(200);
        ui.click_label("Remove (t:elf)");
        ui.wait(200);
        assert_eq!(ui.query(), "bolt ice");
        // The cursor is still at the end.
        ui.input("s");
        assert_eq!(ui.query(), "bolt ices");
    }

    fn width(ui: &mut Ui, label: &str) -> f32 {
        let mut width = 0.;
        ui.update(|window, _| {
            // From the start of the box's text to the end of the ×.
            width = window.find_by_label(label).bounds().right().as_f32();
        });
        width
    }

    #[gpui_kit::test]
    fn a_tag_grows_and_shrinks(cx: &mut TestAppContext) {
        let mut ui = open(cx);
        ui.set("t:creature c:r");
        let start = width(&mut ui, "Remove c:r");
        ui.wait(40);
        let middle = width(&mut ui, "Remove c:r");
        ui.wait(200);
        let end = width(&mut ui, "Remove c:r");
        assert!(start < middle && middle < end, "{start} {middle} {end}");

        ui.click_label("Remove t:creature");
        assert_eq!(ui.query(), "t:creature c:r");
        ui.wait(40);
        let closing = width(&mut ui, "Remove c:r");
        assert!(closing < end, "{closing} {end}");
        // Typing meanwhile isn't lost, and neither tag starts over.
        ui.input(" x");
        ui.wait(200);
        assert_eq!(ui.query(), "c:r x");
        ui.input("y");
        assert_eq!(ui.query(), "c:r xy");
    }

    #[gpui_kit::test]
    fn only_new_tags_appear(cx: &mut TestAppContext) {
        let mut ui = open(cx);
        let ids = |ui: &mut Ui| {
            ui.cx.update(|cx| {
                (ui.state.read(cx).tokens().iter())
                    .map(|t| t.token().id().to_string())
                    .collect::<Vec<_>>()
            })
        };
        ui.set("cmc=3 c:r");
        let before = ids(&mut ui);
        ui.wait(300);
        ui.set("t:elf cmc=4 c:r");
        let after = ids(&mut ui);
        assert_eq!(after[1..], before);
        assert_ne!(after[0], before[0]);
    }

    #[gpui_kit::test]
    fn with_less_motion_nothing_moves(cx: &mut TestAppContext) {
        let mut ui = open(cx);
        ui.cx.update(|cx| cx.set_reduce_motion(true));
        ui.set("t:creature c:r");
        let start = width(&mut ui, "Remove c:r");
        ui.wait(300);
        assert_eq!(width(&mut ui, "Remove c:r"), start);
        ui.click_label("Remove t:creature");
        assert_eq!(ui.query(), "c:r");
    }

    #[gpui_kit::test]
    fn clicking_a_tag_edits_it(cx: &mut TestAppContext) {
        let mut ui = open(cx);
        ui.set("cmc<=3 c:r");
        ui.click_label("cmc<=3");
        assert_eq!(ui.tags(), ["c:r"]);
        ui.press("backspace");
        ui.input("4");
        assert_eq!(ui.query(), "cmc<=4 c:r");
        assert_eq!(ui.tags(), ["c:r"]);
        ui.press("enter");
        assert_eq!(ui.tags(), ["cmc<=4", "c:r"]);
    }

    #[gpui_kit::test]
    fn as_tall_as_the_other_controls(cx: &mut TestAppContext) {
        let mut ui = open(cx);
        for query in ["", "t:creature"] {
            ui.set(query);
            ui.update(|window, _| {
                let height = window.find("box").bounds().size.height;
                assert_eq!(height, ui::CONTROL_HEIGHT);
            });
        }
    }
}

//! How a public deck is doing: its views, likes and comments, in words and on
//! its tile.

use gpui_kit::component::h_flex;
use gpui_kit::component::label::Label;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ElementId, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Svg, TestSupportExt as _, div, px, svg, white,
};
use scrollrack_core::sync::protocol::DeckStats;

use crate::ui;

pub const EYE: &[u8] = include_bytes!("../assets/icons/eye.svg");
pub const HEART: &[u8] = include_bytes!("../assets/icons/heart.svg");
pub const HEART_FILLED: &[u8] = include_bytes!("../assets/icons/heart-fill.svg");
pub const COMMENT: &[u8] = include_bytes!("../assets/icons/comment.svg");
pub const GLOBE: &[u8] = include_bytes!("../assets/icons/globe.svg");
pub const LOCK: &[u8] = include_bytes!("../assets/icons/lock.svg");

/// One of those, on the grid they're drawn on.
pub fn icon(data: &'static [u8], color: impl Into<Hsla>) -> Svg {
    svg()
        .data(data)
        .size(px(14.))
        .flex_none()
        .text_color(color.into())
}

/// "12 views · 3 likes", without what there's none of.
pub fn text(stats: DeckStats) -> String {
    let some = |n: u64, one, many| {
        let n = u32::try_from(n).unwrap_or(u32::MAX);
        (n > 0).then(|| ui::plural(n, one, many))
    };
    let parts: Vec<String> = [
        some(stats.views, "view", "views"),
        some(stats.likes, "like", "likes"),
        some(stats.comments, "comment", "comments"),
    ]
    .into_iter()
    .flatten()
    .collect();
    match parts.is_empty() {
        true => "No views yet".into(),
        false => parts.join(" · "),
    }
}

/// In the corner of a deck's art, across from its colors. `own`: it's the
/// user's, and marked as public among those that aren't. Without `stats` they
/// aren't known yet.
pub fn on_art(id: impl Into<ElementId>, own: bool, stats: Option<DeckStats>) -> AnyElement {
    let about = match (own, stats) {
        (true, Some(stats)) => format!("Public: {}", text(stats)),
        (true, None) => "Public".into(),
        (false, stats) => text(stats.unwrap_or_default()),
    };
    let count = |what: &'static str, data: &'static [u8], n: u64| {
        h_flex()
            .id(what)
            .gap(px(3.))
            .child(icon(data, white()))
            // A label has the theme's color otherwise.
            .child(Label::new(ui::count(n)).text_color(white()))
    };
    div()
        .absolute()
        .bottom_2()
        .right_2()
        .child(
            h_flex()
                .id(id)
                .h(px(21.))
                .px_2()
                .gap_2()
                .rounded_full()
                .bg(gpui_kit::black().opacity(0.45))
                .text_xs()
                .text_color(white())
                .when(own, |pill| pill.child(icon(GLOBE, white())))
                .when_some(stats, |pill, stats| {
                    pill.child(count("views", EYE, stats.views))
                        .child(count("likes", HEART, stats.likes))
                        .child(count("comments", COMMENT, stats.comments))
                })
                .tooltip(move |window, cx| Tooltip::new(about.clone()).build(window, cx))
                .test_support(),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_there_is_is_named() {
        let stats = |views, likes, comments| DeckStats {
            views,
            likes,
            comments,
        };
        assert_eq!(text(stats(0, 0, 0)), "No views yet");
        assert_eq!(text(stats(1, 0, 2)), "1 view · 2 comments");
        assert_eq!(text(stats(12, 1, 0)), "12 views · 1 like");
    }
}

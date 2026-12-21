//! Small presentational pieces shared by the views: prices, card type groups, the format menu and toolbar bits.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::base::{ElementExt as _, Spring, spring};
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, h_flex};
use gpui_kit::{
    AnyElement, App, Bounds, ClipboardItem, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Refineable as _, Rgba, SharedString,
    StatefulInteractiveElement as _, Style, StyleRefinement, Styled as _, TestSupportExt as _,
    Window, canvas, div, point, px, size, svg,
};
use mooligan_core::date::civil_from_days;
use mooligan_core::groups::{GroupSummary, Kind};
use mooligan_core::model::format;

/// Width over height of an SVG's `viewBox`.
pub fn svg_aspect(svg: &str) -> Option<f32> {
    let (_, rest) = svg.split_once("viewBox=")?;
    let quote = rest.chars().next()?;
    let mut numbers = rest[quote.len_utf8()..]
        .split(quote)
        .next()?
        .split([' ', ','])
        .filter(|n| !n.is_empty())
        .skip(2)
        .map(|n| n.parse::<f32>().ok());
    let (width, height) = (numbers.next()??, numbers.next()??);
    (width > 0. && height > 0.).then_some(width / height)
}

pub fn usd(amount: f64) -> String {
    if amount >= 1000. {
        let whole = amount.round() as u64;
        let mut s = whole.to_string();
        let mut i = s.len();
        while i > 3 {
            i -= 3;
            s.insert(i, ',');
        }
        format!("${s}")
    } else {
        format!("${amount:.2}")
    }
}

/// Thousands separators for counts.
pub fn count(n: impl Into<u64>) -> String {
    let mut s = n.into().to_string();
    let mut i = s.len();
    while i > 3 {
        i -= 3;
        s.insert(i, ',');
    }
    s
}

/// A day (since 1970-01-01) as e.g. `Nov 13, 2026`.
pub fn date(day: i32) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (year, month, day) = civil_from_days(day.into());
    format!("{} {day}, {year}", MONTHS[month as usize - 1])
}

pub fn plural(n: u32, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{} {many}", count(n))
    }
}

pub fn format_name(key: Option<&str>) -> SharedString {
    match key {
        Some(k) => format::display_name(k).unwrap_or(k).to_string().into(),
        None => "No format".into(),
    }
}

/// Add the format choices to a menu: the main formats, then the rest, then
/// `none`, the label for not picking one. `pick` gets the chosen key.
pub fn format_menu(
    menu: PopupMenu,
    current: Option<&str>,
    none: &'static str,
    pick: impl Fn(Option<&'static str>, &mut Window, &mut App) + Clone + 'static,
) -> PopupMenu {
    let mut menu = menu.scrollable(true).max_h(px(420.));
    let main = format::MAIN.iter().copied();
    let others = format::ALL
        .iter()
        .copied()
        .filter(|f| !format::MAIN.contains(f));
    for (i, group) in [main.collect::<Vec<_>>(), others.collect()]
        .into_iter()
        .enumerate()
    {
        if i > 0 {
            menu = menu.separator();
        }
        for key in group {
            let pick = pick.clone();
            menu = menu.item(
                PopupMenuItem::new(format::display_name(key).unwrap_or(key))
                    .checked(current == Some(key))
                    .on_click(move |_, window, cx| pick(Some(key), window, cx)),
            );
        }
    }
    let pick = pick.clone();
    menu.separator().item(
        PopupMenuItem::new(none)
            .checked(current.is_none())
            .on_click(move |_, window, cx| pick(None, window, cx)),
    )
}

/// What the cards of a group of this kind are.
pub fn group_kind(kind: Kind) -> &'static str {
    match kind {
        Kind::Owned => "Cards I own",
        Kind::Wanted => "Cards I want",
    }
}

/// Add the groups to a menu under what their cards are, then a last item for
/// a new one. `item` makes a group's; `new_group` is told of the last one.
pub fn group_menu(
    menu: PopupMenu,
    groups: &[GroupSummary],
    item: impl Fn(&GroupSummary) -> PopupMenuItem,
    new_group: impl Fn(&mut Window, &mut App) + 'static,
) -> PopupMenu {
    let mut menu = menu.scrollable(true).max_h(px(360.));
    for kind in Kind::ALL {
        let mut groups = groups.iter().filter(|g| g.group.kind == kind).peekable();
        if groups.peek().is_some() {
            menu = menu.label(group_kind(kind));
            for group in groups {
                menu = menu.item(item(group));
            }
            menu = menu.separator();
        }
    }
    menu.item(PopupMenuItem::new("New group…").on_click(move |_, window, cx| new_group(window, cx)))
}

/// Which group of the main deck a card goes in, from its type line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TypeGroup {
    Creatures,
    Planeswalkers,
    Instants,
    Sorceries,
    Artifacts,
    Enchantments,
    Battles,
    Other,
    Lands,
}

impl TypeGroup {
    pub fn of(type_line: Option<&str>) -> TypeGroup {
        // The front face decides (MDFCs with a land back count as spells).
        let front = type_line
            .unwrap_or("")
            .split("//")
            .next()
            .unwrap_or("")
            .split('—')
            .next()
            .unwrap_or("");
        let has = |t: &str| front.split_whitespace().any(|w| w == t);
        if has("Creature") {
            TypeGroup::Creatures
        } else if has("Land") {
            TypeGroup::Lands
        } else if has("Planeswalker") {
            TypeGroup::Planeswalkers
        } else if has("Instant") {
            TypeGroup::Instants
        } else if has("Sorcery") {
            TypeGroup::Sorceries
        } else if has("Battle") {
            TypeGroup::Battles
        } else if has("Artifact") {
            TypeGroup::Artifacts
        } else if has("Enchantment") {
            TypeGroup::Enchantments
        } else {
            TypeGroup::Other
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TypeGroup::Creatures => "Creatures",
            TypeGroup::Planeswalkers => "Planeswalkers",
            TypeGroup::Instants => "Instants",
            TypeGroup::Sorceries => "Sorceries",
            TypeGroup::Artifacts => "Artifacts",
            TypeGroup::Enchantments => "Enchantments",
            TypeGroup::Battles => "Battles",
            TypeGroup::Other => "Other",
            TypeGroup::Lands => "Lands",
        }
    }
}

/// Copy `text` to the clipboard and say so.
pub fn copy_to_clipboard(text: String, what: &str, window: &mut Window, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    window.push_notification(
        Notification::success(format!("Copied {what} to the clipboard")),
        cx,
    );
}

pub fn notify_success(message: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
    window.push_notification(Notification::success(message.into()), cx);
}

pub fn notify_error(message: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
    window.push_notification(Notification::error(message.into()), cx);
}

/// Size of the icons in a segmented control. The bundled ones are drawn on a
/// grid of this size, so their lines land on whole pixels.
const SEGMENT_ICON: f32 = 14.;

/// One button of a segmented control.
#[derive(Clone, Copy)]
pub struct Segment {
    pub label: &'static str,
    /// An SVG drawn in the label's color, before it.
    pub icon: Option<&'static [u8]>,
    /// Colors while selected, in place of the theme's.
    pub colors: Option<SegmentColors>,
}

/// The colors of a selected [`Segment`].
#[derive(Clone, Copy)]
pub struct SegmentColors {
    /// The highlight behind the label.
    pub fill: Rgba,
    /// The label and its icon.
    pub ink: Rgba,
}

/// A segmented control: one button per label, `selected` highlighted.
pub fn segmented(
    id: &'static str,
    labels: &[&'static str],
    selected: usize,
    on_select: impl Fn(usize, &mut Window, &mut App) + Clone + 'static,
    cx: &App,
) -> AnyElement {
    let segments: Vec<Segment> = labels
        .iter()
        .map(|label| Segment {
            label,
            icon: None,
            colors: None,
        })
        .collect();
    segmented_at(
        id,
        &segments,
        selected,
        selected as f32,
        px(12.),
        on_select,
        cx,
    )
}

/// How long the highlight of [`segmented_sliding`] takes, roughly.
const HIGHLIGHT_SLIDE: Duration = Duration::from_millis(220);

/// [`segmented`] whose highlight slides to a newly clicked label, with
/// `padding` on either side of each button.
///
/// The slide renders the calling view again on each of its frames.
pub fn segmented_sliding(
    id: &'static str,
    segments: &[Segment],
    selected: usize,
    padding: Pixels,
    on_select: impl Fn(usize, &mut Window, &mut App) + Clone + 'static,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    // No bounce, which would push the highlight past the ends.
    let policy = Spring::new(HIGHLIGHT_SLIDE)
        // The spring counts in labels, so this is a fraction of a pixel.
        .with_epsilon(0.002)
        // Shortcuts switch at once.
        .with_travel(!window.last_input_was_keyboard());
    let highlight = spring((id, "highlight"), selected as f32, policy, window, cx);
    segmented_at(id, segments, selected, highlight, padding, on_select, cx)
}

/// A segmented control with its highlight at `highlight`, counted in labels:
/// 1.5 is halfway between the second and the third.
fn segmented_at(
    id: &'static str,
    segments: &[Segment],
    selected: usize,
    highlight: f32,
    padding: Pixels,
    on_select: impl Fn(usize, &mut Window, &mut App) + Clone + 'static,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let colors: Vec<SegmentColors> = segments
        .iter()
        .map(|segment| {
            segment.colors.unwrap_or(SegmentColors {
                fill: theme.background.into(),
                ink: theme.foreground.into(),
            })
        })
        .collect();
    let muted = Rgba::from(theme.muted_foreground);
    let fill = between_labels(segments.len(), highlight)
        .map(|(from, to, t)| mix(colors[from].fill, colors[to].fill, t))
        .unwrap_or_default();
    let mut style = Style::default();
    style.refine(
        &StyleRefinement::default()
            .rounded(theme.radius)
            .bg(fill)
            .shadow_xs(),
    );
    // Every label is measured before anything is painted, so the highlight
    // fits this frame's labels even though it's painted first, below them.
    let measured = Rc::new(RefCell::new(vec![Bounds::default(); segments.len()]));
    h_flex()
        .relative()
        .p(px(2.))
        .gap(px(2.))
        .rounded(theme.radius)
        .bg(theme.muted)
        .child({
            let measured = measured.clone();
            canvas(
                |_, _, _| (),
                move |_, _, window, cx| {
                    if let Some(bounds) = highlight_bounds(&measured.borrow(), highlight) {
                        style.paint(bounds, window, cx, |_, _| ());
                    }
                },
            )
            .absolute()
            .size_0()
        })
        .children(segments.iter().enumerate().map(|(i, segment)| {
            let on_select = on_select.clone();
            let measured = measured.clone();
            let active = i == selected;
            // The ink comes and goes with the highlight: it's only readable
            // on top of it.
            let covered = (1. - (highlight - i as f32).abs()).max(0.);
            let color = mix(muted, colors[i].ink, covered);
            h_flex()
                .id((id, i))
                .gap(px(4.))
                .px(padding)
                .py(px(3.))
                .rounded(theme.radius)
                .text_xs()
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .cursor_pointer()
                .text_color(color)
                .on_click(move |_, window, cx| on_select(i, window, cx))
                .children(segment.icon.map(|icon| {
                    svg()
                        .data(icon)
                        .size(px(SEGMENT_ICON))
                        .flex_none()
                        .text_color(color)
                }))
                .child(segment.label)
                .on_prepaint(move |bounds, _, _| measured.borrow_mut()[i] = bounds)
                .test_support()
        }))
        .into_any_element()
}

/// The labels on either side of `position` (see [`segmented_at`]), and how far
/// it is from the first to the second. `None` without labels.
fn between_labels(count: usize, position: f32) -> Option<(usize, usize, f32)> {
    let position = position.clamp(0., count.checked_sub(1)? as f32);
    Some((
        position.floor() as usize,
        position.ceil() as usize,
        position.fract(),
    ))
}

/// The color `t` of the way from `a` to `b`.
fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let between = |a: f32, b: f32| a + (b - a) * t;
    Rgba {
        r: between(a.r, b.r),
        g: between(a.g, b.g),
        b: between(a.b, b.b),
        a: between(a.a, b.a),
    }
}

/// Where the highlight is at `position` (see [`segmented_at`]), between the
/// two labels nearest to it. It never leaves the labels.
fn highlight_bounds(labels: &[Bounds<Pixels>], position: f32) -> Option<Bounds<Pixels>> {
    let (from, to, t) = between_labels(labels.len(), position)?;
    let (from, to) = (labels[from], labels[to]);
    let between = |a: Pixels, b: Pixels| a + (b - a) * t;
    Some(Bounds::new(
        point(
            between(from.left(), to.left()),
            between(from.top(), to.top()),
        ),
        size(
            between(from.size.width, to.size.width),
            between(from.size.height, to.size.height),
        ),
    ))
}

/// A muted, uppercase-ish section heading.
pub fn section_title(title: impl Into<SharedString>, cx: &App) -> gpui_kit::Div {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(title.into())
}

/// A small button with an icon only.
pub fn icon_button(
    id: impl Into<gpui_kit::ElementId>,
    icon: impl Into<gpui_kit::component::Icon>,
) -> Button {
    use gpui_kit::component::Sizable as _;
    use gpui_kit::component::button::ButtonVariants as _;
    Button::new(id).icon(icon).ghost().xsmall()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_highlight_moves_between_labels() {
        let label =
            |x: f32, width: f32| Bounds::new(point(px(x), px(2.)), size(px(width), px(20.)));
        let labels = [label(0., 40.), label(42., 60.), label(104., 30.)];
        let at = |position| highlight_bounds(&labels, position).unwrap();
        assert_eq!(at(0.), labels[0]);
        assert_eq!(at(0.5), label(21., 50.));
        assert_eq!(at(1.), labels[1]);
        assert_eq!(at(2.), labels[2]);
        // Never past the ends.
        assert_eq!(at(-0.1), labels[0]);
        assert_eq!(at(2.1), labels[2]);
        assert_eq!(highlight_bounds(&[], 0.), None);
    }
}

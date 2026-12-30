//! Small presentational pieces shared by the views: prices, card type symbols, the format menu and toolbar bits.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::base::{ElementExt as _, Spring, spring};
use gpui_kit::component::button::Button;
use gpui_kit::component::dialog::{AlertDialog, Dialog, DialogEntrance};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, h_flex, label::Label, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Bounds, ClipboardItem, Div, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Refineable as _, Rgba, SharedString, Stateful,
    StatefulInteractiveElement as _, Style, StyleRefinement, Styled as _, TestSupportExt as _,
    Window, canvas, div, point, px, size, svg,
};
use scrollrack_core::date::civil_from_days;
use scrollrack_core::decks::arrange::TypeGroup;
use scrollrack_core::groups::{GroupSummary, Kind};
use scrollrack_core::model::{Currency, format};

use crate::preferences::Preferences;

/// How every dialog in the app sits and moves: centered in the window, fading in
/// while it settles the last few pixels on the theme's ease-out, and leaving the
/// same way. gpui-kit's default drops it from the window's top edge to a tenth of
/// the way down, which is a long trip for something opened this often.
/// Reduced motion shows and hides it at once.
pub trait DialogPresentation {
    fn presented(self) -> Self;
}

impl DialogPresentation for Dialog {
    fn presented(self) -> Self {
        self.centered().entrance(DialogEntrance::FadeSlide)
    }
}

impl DialogPresentation for AlertDialog {
    fn presented(self) -> Self {
        self.centered().entrance(DialogEntrance::FadeSlide)
    }
}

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

/// An amount on the marketplace picked in the settings.
pub fn price(amount: f64, cx: &App) -> String {
    money(Preferences::current(cx).marketplace.currency(), amount)
}

/// A line of a tooltip about a price: what `amount` is for, and how much it is.
pub fn price_row(label: &'static str, amount: f64, cx: &App) -> Stateful<Div> {
    h_flex()
        .id(label)
        .justify_between()
        .gap_6()
        .child(Label::new(label).text_color(cx.theme().muted_foreground))
        .child(Label::new(price(amount, cx)))
}

pub fn money(currency: Currency, amount: f64) -> String {
    // The sum of no prices is -0.
    let amount = amount + 0.;
    let number = if amount >= 1000. {
        count(amount.round() as u64)
    } else {
        format!("{amount:.2}")
    };
    match currency {
        Currency::Usd => format!("${number}"),
        Currency::Eur => format!("€{number}"),
        Currency::Tix => format!("{number} tix"),
    }
}

/// A size on the disk, e.g. `129 MB`.
pub fn bytes(bytes: u64) -> String {
    let mb = bytes as f64 / 1e6;
    match mb {
        _ if bytes == 0 => "Empty".into(),
        ..0.95 => "Less than 1 MB".into(),
        ..999.5 => format!("{mb:.0} MB"),
        _ => format!("{:.1} GB", mb / 1e3),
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

/// The type's symbol, an SVG in one color. There's none for the rest.
pub fn type_symbol(kind: TypeGroup) -> Option<&'static [u8]> {
    Some(match kind {
        TypeGroup::Creatures => include_bytes!("../assets/types/creature.svg"),
        TypeGroup::Planeswalkers => include_bytes!("../assets/types/planeswalker.svg"),
        TypeGroup::Instants => include_bytes!("../assets/types/instant.svg"),
        TypeGroup::Sorceries => include_bytes!("../assets/types/sorcery.svg"),
        TypeGroup::Artifacts => include_bytes!("../assets/types/artifact.svg"),
        TypeGroup::Enchantments => include_bytes!("../assets/types/enchantment.svg"),
        TypeGroup::Battles => include_bytes!("../assets/types/battle.svg"),
        TypeGroup::Lands => include_bytes!("../assets/types/land.svg"),
        TypeGroup::Other => return None,
    })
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

/// Height of the toolbar controls: segmented controls and the buttons that
/// open a menu, so the two line up wherever they sit side by side.
pub const CONTROL_HEIGHT: Pixels = px(30.);

/// A toolbar button, sized like a [`segmented`] control and a [`dropdown`]:
/// same height, same label text, so they line up side by side.
pub fn button(id: impl Into<gpui_kit::ElementId>) -> Button {
    use gpui_kit::component::Sizable as _;
    Button::new(id).xsmall().h(CONTROL_HEIGHT).px(px(10.))
}

/// A button that opens a menu, sized like a [`segmented`] control: same
/// height, same label text. Add the label, icon and menu.
pub fn dropdown(id: impl Into<gpui_kit::ElementId>) -> Button {
    button(id).dropdown_caret(true)
}

/// A one-line text box, as tall as the other controls ([`CONTROL_HEIGHT`]).
pub fn text_box(
    state: &gpui_kit::Entity<gpui_kit::component::input::InputState>,
) -> gpui_kit::component::input::Input {
    use gpui_kit::component::Sizable as _;
    let input = gpui_kit::component::input::Input::new(state).small();
    // `Input` has its own `h`, which one-line inputs ignore; this sets the style.
    gpui_kit::Styled::h(input, CONTROL_HEIGHT)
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
}

/// The colors of a selected [`Segment`], or of a button.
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
    segmented_padded(id, labels, selected, px(12.), on_select, cx)
}

/// [`segmented`] with `padding` on either side of each label.
pub fn segmented_padded(
    id: &'static str,
    labels: &[&'static str],
    selected: usize,
    padding: Pixels,
    on_select: impl Fn(usize, &mut Window, &mut App) + Clone + 'static,
    cx: &App,
) -> AnyElement {
    let segments: Vec<Segment> = labels
        .iter()
        .map(|label| Segment { label, icon: None })
        .collect();
    let theme = cx.theme();
    let colors = SegmentColors {
        fill: theme.background.into(),
        ink: theme.foreground.into(),
    };
    segmented_at(
        id,
        &segments,
        Some(selected),
        Some(selected as f32),
        padding,
        Some(cx.theme().muted),
        colors,
        on_select,
        cx,
    )
}

/// How long the highlight of [`segmented_sliding`] takes, roughly.
const HIGHLIGHT_SLIDE: Duration = Duration::from_millis(220);

/// [`segmented`] whose highlight slides to a newly clicked label, with
/// `padding` on either side of each button and nothing behind the others. The
/// highlight is in the accent color. Without one `selected` there's none, and
/// it doesn't slide when it comes back.
///
/// The slide renders the calling view again on each of its frames.
pub fn segmented_sliding(
    id: &'static str,
    segments: &[Segment],
    selected: Option<usize>,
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
    let highlight =
        selected.map(|selected| spring((id, "highlight"), selected as f32, policy, window, cx));
    let theme = cx.theme();
    let colors = SegmentColors {
        fill: theme.primary.into(),
        ink: theme.primary_foreground.into(),
    };
    segmented_at(
        id, segments, selected, highlight, padding, None, colors, on_select, cx,
    )
}

/// A segmented control with its highlight at `highlight`, counted in labels:
/// 1.5 is halfway between the second and the third. `None` hides it.
/// `track` is the color behind all the labels, if any.
#[allow(clippy::too_many_arguments)]
fn segmented_at(
    id: &'static str,
    segments: &[Segment],
    selected: Option<usize>,
    highlight: Option<f32>,
    padding: Pixels,
    track: Option<Hsla>,
    colors: SegmentColors,
    on_select: impl Fn(usize, &mut Window, &mut App) + Clone + 'static,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let muted = Rgba::from(theme.muted_foreground);
    let mut style = Style::default();
    style.refine(
        &StyleRefinement::default()
            .rounded(theme.radius)
            .bg(colors.fill)
            .shadow_xs(),
    );
    // Every label is measured before anything is painted, so the highlight
    // fits this frame's labels even though it's painted first, below them.
    let measured = Rc::new(RefCell::new(vec![Bounds::default(); segments.len()]));
    h_flex()
        .relative()
        .h(CONTROL_HEIGHT)
        .p(px(2.))
        .gap(px(2.))
        .rounded(theme.radius)
        .when_some(track, |s, track| s.bg(track))
        .child({
            let measured = measured.clone();
            canvas(
                |_, _, _| (),
                move |_, _, window, cx| {
                    if let Some(bounds) =
                        highlight.and_then(|at| highlight_bounds(&measured.borrow(), at))
                    {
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
            let active = selected == Some(i);
            // The ink comes and goes with the highlight: it's only readable
            // on top of it.
            let covered = highlight.map_or(0., |at| (1. - (at - i as f32).abs()).max(0.));
            let color = mix(muted, colors.ink, covered);
            h_flex()
                .id((id, i))
                .gap(px(4.))
                .h_full()
                .px(padding)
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
pub fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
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

/// A page section's heading with something at its right end; add the content
/// below it.
pub fn section(title: &'static str, end: Option<AnyElement>) -> gpui_kit::Div {
    v_flex().gap_2().child(
        h_flex()
            .h(px(28.))
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .children(end),
    )
}

/// Each call must be on a line of its own: a label is identified by where it's
/// made.
#[track_caller]
pub fn muted(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    Label::new(text)
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .into_any_element()
}

/// How many tiles at least `tile` wide fit in `width`, one if none does.
pub fn columns(width: f32, tile: f32, gap: f32) -> usize {
    (((width + gap) / (tile + gap)) as usize).max(1)
}

/// How wide each of `columns` tiles is that fill `width`.
pub fn column_width(width: f32, columns: usize, gap: f32) -> f32 {
    (width - gap * (columns - 1) as f32) / columns as f32
}

/// The chevron before a page's title that leaves the page.
pub fn back_button(id: impl Into<gpui_kit::ElementId>, tooltip: &'static str) -> Button {
    use gpui_kit::component::button::ButtonVariants as _;
    use gpui_kit::component::{Icon, IconName};
    Button::new(id)
        .ghost()
        .w_8()
        .px_0()
        // The chevron lines up with what's below it, not the button's edge.
        .ml(px(-8.))
        // As a child: a button sizes its own icon, too small for a title.
        .child(Icon::new(IconName::ChevronLeft).size_6())
        .tooltip(tooltip)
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
    fn nothing_costs_nothing() {
        let usd = |amount| money(Currency::Usd, amount);
        assert_eq!(usd([0.; 0].iter().sum()), "$0.00");
        assert_eq!(usd(1.5), "$1.50");
        assert_eq!(usd(1234.5), "$1,235");
        assert_eq!(money(Currency::Eur, 1234.5), "€1,235");
        assert_eq!(money(Currency::Tix, 0.02), "0.02 tix");
    }

    #[test]
    fn sizes_are_rounded() {
        assert_eq!(bytes(0), "Empty");
        assert_eq!(bytes(12_000), "Less than 1 MB");
        assert_eq!(bytes(129_400_000), "129 MB");
        assert_eq!(bytes(999_700_000), "1.0 GB");
    }

    #[test]
    fn columns_fill_the_width() {
        assert_eq!(columns(100., 180., 16.), 1);
        assert_eq!(columns(375., 180., 16.), 1);
        assert_eq!(columns(376., 180., 16.), 2);
        assert_eq!(column_width(376., 2, 16.), 180.);
        assert_eq!(column_width(300., 1, 16.), 300.);
    }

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

//! Small presentational pieces shared by the views: prices, card type groups, the format menu and toolbar bits.

use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, h_flex};
use gpui_kit::{
    AnyElement, App, ClipboardItem, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window, div, px,
};
use mooligan_core::date::civil_from_days;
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

pub fn notify_error(message: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
    window.push_notification(Notification::error(message.into()), cx);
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

/// [`segmented`] with `padding` on either side of each label, for where
/// room is tight.
pub fn segmented_padded(
    id: &'static str,
    labels: &[&'static str],
    selected: usize,
    padding: gpui_kit::Pixels,
    on_select: impl Fn(usize, &mut Window, &mut App) + Clone + 'static,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    h_flex()
        .p(px(2.))
        .gap(px(2.))
        .rounded(theme.radius)
        .bg(theme.muted)
        .children(labels.iter().enumerate().map(|(i, label)| {
            let on_select = on_select.clone();
            let active = i == selected;
            div()
                .id((id, i))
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
                .text_color(if active {
                    theme.foreground
                } else {
                    theme.muted_foreground
                })
                .when_active(active, theme.background)
                .on_click(move |_, window, cx| on_select(i, window, cx))
                .child(*label)
                .test_support()
        }))
        .into_any_element()
}

trait WhenActive {
    fn when_active(self, active: bool, bg: Hsla) -> Self;
}

impl WhenActive for gpui_kit::Stateful<gpui_kit::Div> {
    fn when_active(self, active: bool, bg: Hsla) -> Self {
        if active {
            self.bg(bg).shadow_xs()
        } else {
            self
        }
    }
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
    icon: gpui_kit::component::IconName,
) -> Button {
    use gpui_kit::component::Sizable as _;
    use gpui_kit::component::button::ButtonVariants as _;
    Button::new(id).icon(icon).ghost().xsmall()
}

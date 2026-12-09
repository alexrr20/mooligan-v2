//! Small presentational pieces shared by the views: mana symbols, color
//! pips, prices, card type groups, the format menu and toolbar bits.

use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, h_flex};
use gpui_kit::{
    AnyElement, App, ClipboardItem, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    px, rgb,
};
use mooligan_core::model::{color, format};

/// Size of an inline mana symbol.
const SYMBOL: f32 = 15.;

/// Background of a mana symbol or color pip (Scryfall-like pastels).
fn symbol_color(symbol: &str) -> Hsla {
    // Hybrid and Phyrexian symbols take their first color.
    let first = symbol
        .split('/')
        .find(|p| matches!(*p, "W" | "U" | "B" | "R" | "G"))
        .unwrap_or("");
    rgb(match first {
        "W" => 0xf8f4d8,
        "U" => 0xb3cee9,
        "B" => 0xb9afaa,
        "R" => 0xeb9f82,
        "G" => 0x9fc49a,
        _ => 0xcac5c0,
    })
    .into()
}

/// The symbols of a mana cost in order (`{2}{R}{R}` → `2`, `R`, `R`), with
/// `None` for a `//` face separator.
fn symbols(cost: &str) -> Vec<Option<String>> {
    let mut out = Vec::new();
    let mut rest = cost;
    while !rest.is_empty() {
        if let Some(stripped) = rest.strip_prefix('{') {
            match stripped.find('}') {
                Some(end) => {
                    out.push(Some(stripped[..end].to_uppercase()));
                    rest = &stripped[end + 1..];
                }
                None => break,
            }
        } else if let Some(stripped) = rest.strip_prefix("//") {
            out.push(None);
            rest = stripped;
        } else {
            let mut chars = rest.chars();
            chars.next();
            rest = chars.as_str();
        }
    }
    out
}

fn symbol(text: &str, size: f32) -> AnyElement {
    let label: String = text.replace('/', "");
    let small = label.chars().count() > 1;
    div()
        .size(px(size))
        .flex_none()
        .rounded_full()
        .bg(symbol_color(text))
        .text_color(rgb(0x1d1d1d))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(if small { size * 0.48 } else { size * 0.66 }))
        .font_weight(FontWeight::BOLD)
        .line_height(px(size))
        .child(label)
        .into_any_element()
}

/// A mana cost as a row of colored symbols.
pub fn mana_cost(cost: &str, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    h_flex()
        .gap(px(2.))
        .flex_none()
        .children(symbols(cost).into_iter().map(|s| {
            match s {
                Some(s) => symbol(&s, SYMBOL),
                None => div()
                    .px_1()
                    .text_xs()
                    .text_color(muted)
                    .child("//")
                    .into_any_element(),
            }
        }))
        .into_any_element()
}

/// Pips for a color bitmask in WUBRG order; colorless shows a `C` pip.
pub fn color_pips(mask: u8, size: f32) -> AnyElement {
    let colors: Vec<&str> = [
        (color::W, "W"),
        (color::U, "U"),
        (color::B, "B"),
        (color::R, "R"),
        (color::G, "G"),
    ]
    .into_iter()
    .filter(|(bit, _)| mask & bit != 0)
    .map(|(_, l)| l)
    .collect();
    let colors = if colors.is_empty() { vec!["C"] } else { colors };
    h_flex()
        .gap(px(2.))
        .children(colors.into_iter().map(|c| {
            div()
                .size(px(size))
                .rounded_full()
                .bg(symbol_color(c))
                .border_1()
                .border_color(gpui_kit::black().opacity(0.25))
        }))
        .into_any_element()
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
/// "No format". `pick` gets the chosen key.
pub fn format_menu(
    menu: PopupMenu,
    current: Option<&str>,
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
        PopupMenuItem::new("No format")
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
                .px_3()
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

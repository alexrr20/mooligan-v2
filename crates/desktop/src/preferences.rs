//! What's picked on the settings page ([`crate::settings_view`]), for the
//! whole app to read: a global, kept as settings in the user database. They
//! are about this device, so they aren't synced.

use gpui_kit::base::{ReduceMotionPreference, set_reduce_motion_preference};
use gpui_kit::component::{ActiveTheme as _, Theme, ThemeMode};
use gpui_kit::{App, Context, Global, Hsla, Rgba, Subscription, Window, rgb};
use scrollrack_core::model::{Marketplace, format};

use crate::app::Tab;
use crate::ui::{self, SegmentColors};
use crate::user_data::UserData;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preferences {
    pub appearance: Appearance,
    pub accent: Accent,
    /// Of the cards in every grid.
    pub card_size: CardSize,
    pub motion: ReduceMotionPreference,
    /// Whose prices are shown.
    pub marketplace: Marketplace,
    /// The tab the app opens on.
    pub start: Tab,
    /// Whether Home has Magic news, which are fetched from their sites.
    pub news: bool,
    /// The format new decks start with, a [`format::ALL`] key.
    pub format: Option<&'static str>,
    /// Whether new cards and prices are downloaded without being asked for.
    pub card_updates: bool,
    /// Whether new versions of the app are.
    pub app_updates: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Preferences {
            appearance: Appearance::default(),
            accent: Accent::default(),
            card_size: CardSize::default(),
            motion: ReduceMotionPreference::default(),
            marketplace: Marketplace::default(),
            start: Tab::Home,
            news: true,
            format: None,
            card_updates: true,
            app_updates: true,
        }
    }
}

impl Global for Preferences {}

/// The names of the settings, in the order of [`Preferences::values`].
const NAMES: [&str; 10] = [
    "appearance",
    "accent",
    "card_size",
    "motion",
    "marketplace",
    "start_tab",
    "home_news",
    "default_format",
    "card_updates",
    "app_updates",
];

impl Preferences {
    pub fn current(cx: &App) -> Preferences {
        cx.try_global().copied().unwrap_or_default()
    }

    /// What was picked, and the usual for the rest.
    pub fn load(user: &UserData) -> Preferences {
        let values = user.settings(NAMES).unwrap_or_else(|e| {
            eprintln!("can't read the settings: {e}");
            Default::default()
        });
        let [
            appearance,
            accent,
            card_size,
            motion,
            marketplace,
            start,
            news,
            format,
            card_updates,
            app_updates,
        ] = values;
        let usual = Preferences::default();
        Preferences {
            appearance: picked(appearance, &Appearance::ALL, Appearance::key),
            accent: picked(accent, &Accent::ALL, Accent::key),
            card_size: picked(card_size, &CardSize::ALL, CardSize::key),
            motion: picked(motion, &MOTIONS, motion_key),
            marketplace: (marketplace.and_then(|key| Marketplace::from_key(&key)))
                .unwrap_or_default(),
            start: (start.and_then(|key| Tab::from_key(&key))).unwrap_or(usual.start),
            news: news.map_or(usual.news, |news| news != "off"),
            format: format.and_then(|key| format::ALL.iter().copied().find(|f| *f == key)),
            card_updates: card_updates.map_or(usual.card_updates, |on| on != "off"),
            app_updates: app_updates.map_or(usual.app_updates, |on| on != "off"),
        }
    }

    /// As settings, in the order of [`NAMES`].
    fn values(&self) -> [&'static str; 10] {
        [
            self.appearance.key(),
            self.accent.key(),
            self.card_size.key(),
            motion_key(self.motion),
            self.marketplace.as_str(),
            self.start.key(),
            if self.news { "on" } else { "off" },
            self.format.unwrap_or_default(),
            if self.card_updates { "on" } else { "off" },
            if self.app_updates { "on" } else { "off" },
        ]
    }

    /// Go by these from now on. They still have to be saved, see
    /// [`Self::queue`].
    pub fn apply(self, window: &mut Window, cx: &mut App) {
        let before = Preferences::current(cx);
        cx.set_global(self);
        if (before.appearance, before.accent) != (self.appearance, self.accent) {
            apply_theme(window, cx);
        }
        if before.motion != self.motion {
            set_reduce_motion_preference(self.motion, cx);
        }
    }

    /// Have [`UserData::save_settings`] write what's different from `before`.
    pub fn queue(&self, before: &Preferences, user: &UserData) {
        let changed = (NAMES.into_iter())
            .zip(self.values().into_iter().zip(before.values()))
            .filter(|(_, (now, before))| now != before)
            .map(|(name, (now, _))| (name, now.to_string()));
        user.queue_settings(changed);
    }
}

fn picked<T: Copy + Default>(
    value: Option<String>,
    all: &[T],
    key: impl Fn(T) -> &'static str,
) -> T {
    value
        .and_then(|value| all.iter().copied().find(|t| key(*t) == value))
        .unwrap_or_default()
}

/// Run `changed` on the view whenever another marketplace is picked.
pub fn on_marketplace<V: 'static>(
    cx: &mut Context<V>,
    changed: impl Fn(&mut V, &mut Context<V>) + 'static,
) -> Subscription {
    let mut last = Preferences::current(cx).marketplace;
    cx.observe_global::<Preferences>(move |this, cx| {
        let now = Preferences::current(cx).marketplace;
        if now != last {
            last = now;
            changed(this, cx);
        }
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Appearance {
    /// Light or dark as the system is.
    #[default]
    System,
    Light,
    Dark,
}

impl Appearance {
    pub const ALL: [Appearance; 3] = [Appearance::System, Appearance::Light, Appearance::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Appearance::System => "System",
            Appearance::Light => "Light",
            Appearance::Dark => "Dark",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Appearance::System => "system",
            Appearance::Light => "light",
            Appearance::Dark => "dark",
        }
    }
}

/// How big the cards in grids are.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CardSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl CardSize {
    pub const ALL: [CardSize; 3] = [CardSize::Small, CardSize::Medium, CardSize::Large];

    pub fn label(self) -> &'static str {
        match self {
            CardSize::Small => "Small",
            CardSize::Medium => "Medium",
            CardSize::Large => "Large",
        }
    }

    fn key(self) -> &'static str {
        match self {
            CardSize::Small => "small",
            CardSize::Medium => "medium",
            CardSize::Large => "large",
        }
    }

    /// The narrowest a card gets: a grid has as many columns as fit, and they
    /// fill its width.
    pub fn min_width(self) -> f32 {
        match self {
            CardSize::Small => 150.,
            CardSize::Medium => 180.,
            CardSize::Large => 240.,
        }
    }
}

pub const MOTIONS: [ReduceMotionPreference; 3] = [
    ReduceMotionPreference::System,
    ReduceMotionPreference::Reduce,
    ReduceMotionPreference::Allow,
];

fn motion_key(motion: ReduceMotionPreference) -> &'static str {
    match motion {
        ReduceMotionPreference::System => "system",
        ReduceMotionPreference::Reduce => "reduced",
        ReduceMotionPreference::Allow => "full",
    }
}

/// The color of the selected tab, buttons, checkboxes, outlines and the like.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Accent {
    /// The theme's own black and white.
    #[default]
    Neutral,
    Yellow,
    Blue,
    Orange,
    Green,
    Pink,
    Purple,
}

impl Accent {
    pub const ALL: [Accent; 7] = [
        Accent::Neutral,
        Accent::Yellow,
        Accent::Blue,
        Accent::Orange,
        Accent::Green,
        Accent::Pink,
        Accent::Purple,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Accent::Neutral => "Neutral",
            Accent::Yellow => "Yellow",
            Accent::Blue => "Blue",
            Accent::Orange => "Orange",
            Accent::Green => "Green",
            Accent::Pink => "Pink",
            Accent::Purple => "Purple",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Accent::Neutral => "neutral",
            Accent::Yellow => "yellow",
            Accent::Blue => "blue",
            Accent::Orange => "orange",
            Accent::Green => "green",
            Accent::Pink => "pink",
            Accent::Purple => "purple",
        }
    }

    /// `None` for the theme's own. Each pair is from one of the stickers in
    /// Allo's specimen, but for the yellow. They bring their own background,
    /// so they suit light and dark themes alike.
    pub fn colors(self) -> Option<SegmentColors> {
        let (fill, ink) = match self {
            Accent::Neutral => return None,
            Accent::Yellow => (0xffe14a, 0x5a3e00),
            Accent::Blue => (0x00a6ff, 0x020a77),
            Accent::Orange => (0xff9f2e, 0x732600),
            Accent::Green => (0x12ffa2, 0x025a37),
            Accent::Pink => (0xff5585, 0x690019),
            Accent::Purple => (0xd3cbff, 0x5d10ba),
        };
        Some(SegmentColors {
            fill: rgb(fill),
            ink: rgb(ink),
        })
    }
}

/// The color to outline what's picked or in use with. Unlike the theme's
/// `primary`, it stands out from the background with every accent.
pub fn outline(cx: &App) -> Hsla {
    let theme = cx.theme();
    match Preferences::current(cx).accent {
        Accent::Neutral => theme.primary,
        _ => theme.ring,
    }
}

/// The accent for text on the background: its ink on a light one, its fill on
/// a dark one. The neutral accent's ink is that of the background itself.
pub fn accent_text(cx: &App) -> Hsla {
    let theme = cx.theme();
    match Preferences::current(cx).accent {
        Accent::Neutral => theme.primary,
        _ if theme.mode.is_dark() => theme.primary,
        _ => theme.primary_foreground,
    }
}

/// Set the theme up as picked. Call it again when the system's appearance
/// changes.
pub fn apply_theme(window: &mut Window, cx: &mut App) {
    let preferences = Preferences::current(cx);
    // Each of these starts from the theme's own colors.
    match preferences.appearance {
        Appearance::System => Theme::sync_system_appearance(Some(window), cx),
        Appearance::Light => Theme::change(ThemeMode::Light, Some(window), cx),
        Appearance::Dark => Theme::change(ThemeMode::Dark, Some(window), cx),
    }
    if let Some(colors) = preferences.accent.colors() {
        Theme::update(cx, |theme| tint(theme, colors));
    }
}

fn tint(theme: &mut Theme, SegmentColors { fill, ink }: SegmentColors) {
    let shade = |t| Hsla::from(ui::mix(fill, ink, t));
    let (hover, active) = (shade(0.1), shade(0.2));
    let line = Hsla::from(line(fill, ink, theme.background.into()));
    let (fill, ink) = (Hsla::from(fill), Hsla::from(ink));

    theme.primary = fill;
    theme.primary_hover = hover;
    theme.primary_active = active;
    theme.primary_foreground = ink;
    theme.button_primary = fill;
    theme.button_primary_hover = hover;
    theme.button_primary_active = active;
    theme.button_primary_foreground = ink;

    theme.ring = line;
    theme.caret = line;
    theme.drag_border = line;
    theme.progress_bar = line;
    theme.slider_bar = line;
    theme.chart_1 = line;
    theme.selection = line.opacity(0.3);
}

/// The contrast that lines and the like need, by WCAG 2.
const LINE_CONTRAST: f32 = 3.;

/// `fill` with as much `ink` as it takes to see a line of it on `background`.
fn line(fill: Rgba, ink: Rgba, background: Rgba) -> Rgba {
    (0..=20)
        .map(|i| ui::mix(fill, ink, i as f32 / 20.))
        .find(|color| contrast(*color, background) >= LINE_CONTRAST)
        .unwrap_or(fill)
}

/// The contrast ratio of two opaque colors, by WCAG 2.
pub(crate) fn contrast(a: Rgba, b: Rgba) -> f32 {
    let luminance = |c: Rgba| {
        let linear = |c: f32| match c {
            c if c <= 0.04045 => c / 12.92,
            c => ((c + 0.055) / 1.055).powf(2.4),
        };
        0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_accent_can_be_seen() {
        for accent in Accent::ALL {
            let Some(SegmentColors { fill, ink }) = accent.colors() else {
                continue;
            };
            let name = accent.label();
            // Pink has the least, 4.3.
            assert!(contrast(fill, ink) >= 4.2, "{name}: text on a button");
            for background in [rgb(0xffffff), rgb(0x0a0a0a)] {
                let line = line(fill, ink, background);
                assert!(contrast(line, background) >= LINE_CONTRAST, "{name}");
            }
        }
        // What's bright enough is left alone.
        let yellow = Accent::Yellow.colors().unwrap();
        assert_eq!(line(yellow.fill, yellow.ink, rgb(0x0a0a0a)), yellow.fill);
    }
}

//! Mana and other card symbols, drawn with Scryfall's SVGs of the official
//! artwork (bundled, see `assets/mana`): single symbols, mana costs, color
//! pips, and rules text with symbols in it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use gpui_kit::component::{ActiveTheme as _, h_flex};
use gpui_kit::{
    AnyElement, App, Bounds, Corners, DevicePixels, FontWeight, HighlightStyle, Hsla, IntoElement,
    ParentElement as _, Pixels, RenderImage, Rgba, Styled as _, StyledText, SvgSize, Window,
    canvas, div, point, px, rgb, size,
};
use scrollrack_core::model::color;

use crate::ui::svg_aspect;

/// Size of an inline mana symbol.
const SYMBOL: f32 = 16.;
/// Height of a symbol in rules text, relative to the font size.
const IN_TEXT: f32 = 0.9;

macro_rules! svgs {
    ($($name:literal,)*) => {
        &[$(($name, include_str!(concat!("../assets/mana/", $name, ".svg")))),*]
    };
}

/// Name (as [`Symbol::find`] writes it) and SVG, sorted by name.
static SVGS: &[(&str, &str)] = svgs![
    "0", "1", "10", "100", "1000000", "11", "12", "13", "14", "15", "16", "17", "18", "19", "2",
    "20", "2B", "2G", "2R", "2U", "2W", "3", "4", "5", "6", "7", "8", "9", "A", "B", "BG", "BGP",
    "BP", "BR", "BRP", "C", "CB", "CG", "CHAOS", "CP", "CR", "CU", "CW", "D", "E", "G", "GP", "GU",
    "GUP", "GW", "GWP", "H", "HALF", "HR", "HW", "INFINITY", "L", "P", "PW", "Q", "R", "RG", "RGP",
    "RP", "RW", "RWP", "S", "T", "TK", "U", "UB", "UBP", "UP", "UR", "URP", "W", "WB", "WBP", "WP",
    "WU", "WUP", "X", "Y", "Z",
];

/// Symbols that are only a black shape, without a disc behind it. They take
/// the text color, or they'd be invisible on a dark background.
const PLAIN: [&str; 9] = ["CHAOS", "D", "E", "H", "L", "P", "PW", "TK", "Q"];

/// A card symbol there's artwork for.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Symbol {
    /// In [`SVGS`].
    index: usize,
    /// Width over height.
    aspect: f32,
}

impl Symbol {
    /// The symbol for the text between the braces: `W`, `2/W`, `g/u/p`.
    fn find(text: &str) -> Option<Symbol> {
        let name = match text {
            "½" => "HALF".to_string(),
            "∞" => "INFINITY".to_string(),
            _ => text.replace('/', "").to_uppercase(),
        };
        let index = SVGS.binary_search_by(|(n, _)| (*n).cmp(&name)).ok()?;
        let aspect = svg_aspect(SVGS[index].1).unwrap_or(1.);
        Some(Symbol { index, aspect })
    }

    /// Draw the symbol in the middle of `bounds`, `height` tall.
    fn paint(self, bounds: Bounds<Pixels>, height: Pixels, window: &mut Window, cx: &mut App) {
        // Rasterized for exactly the pixels it covers, and aligned to them:
        // scaled-down textures look ragged at this size.
        let scale = window.scale_factor();
        let device = |p: Pixels| (f32::from(p) * scale).round();
        let (w, h) = (device(height * self.aspect).max(1.), device(height).max(1.));
        let Some(image) = self.rasterize(w as i32, h as i32, cx) else {
            return;
        };
        let center = bounds.center();
        let snap = |middle: Pixels, length: f32| {
            px((f32::from(middle) * scale - length / 2.).round() / scale)
        };
        let target = Bounds {
            origin: point(snap(center.x, w), snap(center.y, h)),
            size: size(px(w / scale), px(h / scale)),
        };
        if let Err(e) = window.paint_image(target, target, Corners::default(), image, 0, false) {
            eprintln!("can't draw symbol {}: {e}", SVGS[self.index].0);
        }
    }

    fn rasterize(self, width: i32, height: i32, cx: &App) -> Option<Arc<RenderImage>> {
        type Key = (usize, i32, i32, Option<(u32, u32)>);
        thread_local! {
            /// Few entries: the sizes and themes in use.
            static IMAGES: RefCell<HashMap<Key, Arc<RenderImage>>> = RefCell::default();
        }
        let (name, svg) = SVGS[self.index];
        let colors = PLAIN.contains(&name).then(|| {
            let theme = cx.theme();
            (hex(theme.foreground), hex(theme.background))
        });
        let key = (self.index, width, height, colors);
        if let Some(image) = IMAGES.with_borrow(|images| images.get(&key).cloned()) {
            return Some(image);
        }
        let recolored = colors.map(|(fg, bg)| recolor(svg, fg, bg));
        let svg = recolored.as_deref().unwrap_or(svg);
        let renderer = cx.svg_renderer();
        let image = renderer
            .parse_svg(svg.as_bytes())
            .and_then(|svg| {
                let size = size(DevicePixels(width), DevicePixels(height));
                renderer.render_parsed(&svg, SvgSize::ExactSize(size))
            })
            .inspect_err(|e| eprintln!("can't render symbol {name}: {e}"))
            .ok()?;
        IMAGES.with_borrow_mut(|images| images.insert(key, image.clone()));
        Some(image)
    }
}

fn hex(color: Hsla) -> u32 {
    u32::from(Rgba::from(color)) >> 8
}

/// Black parts of `svg` become `fg` and white ones `bg` (`0xRRGGBB`).
fn recolor(svg: &str, fg: u32, bg: u32) -> String {
    let mut out = String::with_capacity(svg.len() + 32);
    let mut rest = svg;
    while let Some(at) = rest.find('#') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let len = rest
            .find(|c: char| !c.is_ascii_hexdigit())
            .unwrap_or(rest.len());
        let color = match rest[..len].to_ascii_lowercase().as_str() {
            "000" | "000000" | "0d0f0f" | "111212" => format!("{fg:06x}"),
            "fff" | "ffffff" => format!("{bg:06x}"),
            other => other.to_string(),
        };
        out.push('#');
        out.push_str(&color);
        rest = &rest[len..];
    }
    out.push_str(rest);
    out
}

/// One symbol by the text between its braces, e.g. `W`, `2` or `G/U`.
pub fn symbol(text: &str, size: f32) -> AnyElement {
    match Symbol::find(text) {
        Some(symbol) => canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| symbol.paint(bounds, px(size), window, cx),
        )
        .w(px(size * symbol.aspect))
        .h(px(size))
        .flex_none()
        .into_any_element(),
        None => unknown(text, size),
    }
}

/// Stand-in for a symbol newer than the bundled ones.
fn unknown(text: &str, size: f32) -> AnyElement {
    let label: String = text.replace('/', "");
    let small = label.chars().count() > 1;
    div()
        .size(px(size))
        .flex_none()
        .rounded_full()
        .bg(rgb(0xcac5c0))
        .text_color(rgb(0x0d0f0f))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(if small { size * 0.48 } else { size * 0.66 }))
        .font_weight(FontWeight::BOLD)
        .line_height(px(size))
        .child(label)
        .into_any_element()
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

/// A mana cost as a row of symbols.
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

/// Symbols for a color bitmask in WUBRG order; `C` for colorless.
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
        .children(colors.into_iter().map(|c| symbol(c, size)))
        .into_any_element()
}

/// Letter that holds a symbol's place in a line of text: a bit wider than a
/// symbol, and lines don't break between it and the punctuation next to it.
const PLACEHOLDER: char = 'W';

/// Split a line of rules text into the text to lay out, with each symbol
/// replaced by placeholders, and where the symbols go. Symbols there's no
/// artwork for stay as written.
fn place_symbols(line: &str) -> (String, Vec<(Range<usize>, Symbol)>) {
    let mut text = String::with_capacity(line.len());
    let mut places = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find('{') {
        text.push_str(&rest[..open]);
        rest = &rest[open..];
        let found = rest
            .find('}')
            .and_then(|end| Some((end, Symbol::find(&rest[1..end])?)));
        match found {
            Some((end, symbol)) => {
                let start = text.len();
                // Energy is a hair wider than tall; that still fits one.
                let letters = (symbol.aspect - 0.1).ceil().max(1.) as usize;
                text.extend(std::iter::repeat_n(PLACEHOLDER, letters));
                places.push((start..text.len(), symbol));
                rest = &rest[end + 1..];
            }
            None => {
                text.push('{');
                rest = &rest[1..];
            }
        }
    }
    text.push_str(rest);
    (text, places)
}

/// One line (paragraph) of rules text, with its symbols drawn in place.
pub fn rules_text(line: &str) -> AnyElement {
    let (text, places) = place_symbols(line);
    if places.is_empty() {
        return div().child(text).into_any_element();
    }
    let hidden = HighlightStyle {
        fade_out: Some(1.),
        ..Default::default()
    };
    let text = StyledText::new(text)
        .with_highlights(places.iter().map(|(range, _)| (range.clone(), hidden)));
    let layout = text.layout().clone();
    div()
        .relative()
        .child(text)
        .child(
            canvas(
                |_, _, _| {},
                move |_, _, window, cx| {
                    let line_height = layout.line_height();
                    let font_size = window.text_style().font_size;
                    let height = font_size.to_pixels(window.rem_size()) * IN_TEXT;
                    for (range, symbol) in places {
                        let Some(start) = layout.position_for_index(range.start) else {
                            continue;
                        };
                        // The next character may be on the next line.
                        let width = layout
                            .position_for_index(range.end)
                            .filter(|end| end.y == start.y && end.x > start.x)
                            .map_or(height * symbol.aspect, |end| end.x - start.x);
                        let place = Bounds {
                            origin: start,
                            size: size(width, line_height),
                        };
                        symbol.paint(place, height, window, cx);
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_symbols() {
        assert!(SVGS.is_sorted_by(|a, b| a.0 < b.0));
        for text in [
            "W", "u", "10", "X", "T", "Q", "E", "S", "C", "2/W", "G/U", "g/u/p", "C/P", "CHAOS",
            "½", "∞", "1000000",
        ] {
            assert!(Symbol::find(text).is_some(), "{text}");
        }
        for text in ["", "nope", "W/W"] {
            assert_eq!(Symbol::find(text), None, "{text}");
        }
        for (name, svg) in SVGS {
            assert!(svg_aspect(svg).is_some(), "{name}");
        }
    }

    #[test]
    fn places_symbols_in_text() {
        let (text, places) = place_symbols("{T}: Add {G/U}{100}. {Nope} {");
        assert_eq!(text, "W: Add WWW. {Nope} {");
        assert_eq!(place_symbols("{E}").0, "W");
        let ranges: Vec<_> = places.into_iter().map(|(r, _)| r).collect();
        assert_eq!(ranges, [0..1, 7..8, 8..10]);
    }

    #[test]
    fn recolors_black_and_white() {
        assert_eq!(
            recolor(
                "<a fill='#000' stroke='#FFF'/><b fill=\"#CAC5C0\"/>",
                0xeeeeee,
                0x111111
            ),
            "<a fill='#eeeeee' stroke='#111111'/><b fill=\"#cac5c0\"/>"
        );
    }
}

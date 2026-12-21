//! Reading RSS 2.0 and Atom feeds.

use roxmltree::{Document, Node};

use super::{Error, KEPT, Source, Story};
use crate::date;

/// The stories in a feed that [`Source`] wants, in the feed's order. Entries
/// without a title, a web address or a date are left out.
pub(super) fn feed(xml: &str, source: &Source) -> Result<Vec<Story>, Error> {
    // Feeds with a DTD are refused, which rules out entity bombs.
    let doc = Document::parse(xml.trim_start_matches('\u{feff}').trim_start())?;
    let entries: Vec<Node> = doc
        .descendants()
        .filter(|n| matches!(n.tag_name().name(), "item" | "entry"))
        .collect();
    if entries.is_empty() {
        return Err(Error::NoStories);
    }
    Ok(entries
        .into_iter()
        .filter(|entry| wanted(*entry, source))
        .filter_map(|entry| story(entry, source))
        .take(KEPT)
        .collect())
}

fn wanted(entry: Node, source: &Source) -> bool {
    let is_in = |category: &str| {
        entry
            .children()
            .filter(|n| n.has_tag_name("category"))
            .any(|n| plain(&text(n)).eq_ignore_ascii_case(category))
    };
    source.only.is_none_or(is_in) && !source.except.iter().any(|c| is_in(c))
}

fn story(entry: Node, source: &Source) -> Option<Story> {
    let child = |name: &str| entry.children().find(|n| n.tag_name().name() == name);
    let title = plain(&text(child("title")?));
    let url = entry
        .children()
        .filter(|n| n.tag_name().name() == "link")
        .find_map(|link| match link.attribute("href") {
            // Atom, which can also link to e.g. the feed itself.
            Some(href) => {
                (link.attribute("rel").unwrap_or("alternate") == "alternate").then(|| href.into())
            }
            None => Some(text(link)),
        })?;
    let url = url.trim();
    let published_at = ["pubDate", "published", "updated"]
        .iter()
        .find_map(|name| timestamp(text(child(name)?).trim()))?;
    let web = url.starts_with("https://") || url.starts_with("http://");
    (web && !title.is_empty()).then(|| Story {
        title,
        url: url.to_string(),
        source: source.name.to_string(),
        published_at,
    })
}

/// All the text in an element.
fn text(node: Node) -> String {
    node.descendants()
        .filter(|n| n.is_text())
        .filter_map(|n| n.text())
        .collect()
}

/// HTML as plain text on one line: tags dropped, entities decoded.
pub(super) fn plain(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    // Whether a `>` may still follow: looking for one from every `<` would
    // take quadratic time.
    let mut closes = true;
    while let Some(i) = rest.find(['<', '&']) {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let tag = closes
            && rest.starts_with('<')
            && rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!');
        let end = if tag { rest.find('>') } else { None };
        closes &= !tag || end.is_some();
        if let Some(end) = end {
            rest = &rest[end + 1..];
        } else if rest.starts_with('&')
            && let Some((c, len)) = entity(rest)
        {
            out.push(c);
            rest = &rest[len..];
        } else {
            out.push_str(&rest[..1]);
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The character the entity at the start of `s` stands for, and its length.
fn entity(s: &str) -> Option<(char, usize)> {
    let end = s.bytes().take(12).position(|b| b == b';')?;
    let name = s.get(1..end)?;
    let c = if let Some(number) = name.strip_prefix('#') {
        let code = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => number.parse().ok()?,
        };
        char::from_u32(code).filter(|c| !c.is_control())?
    } else {
        match name {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            "nbsp" => ' ',
            "lsquo" => '‘',
            "rsquo" => '’',
            "ldquo" => '“',
            "rdquo" => '”',
            "ndash" => '–',
            "mdash" => '—',
            "hellip" => '…',
            "eacute" => 'é',
            "trade" => '™',
            "reg" => '®',
            _ => return None,
        }
    };
    Some((c, end + 1))
}

/// An RSS (`Mon, 21 Dec 2026 11:31:19 +0000`) or Atom
/// (`2026-12-21T04:00:04Z`) date and time, as Unix milliseconds.
pub(super) fn timestamp(s: &str) -> Option<i64> {
    let (day, time, zone) = if let Some((ymd, rest)) = s.split_once('T')
        && let Some(day) = date::parse_ymd(ymd)
    {
        let zone = rest.find(['Z', '+', '-'])?;
        (i64::from(day), &rest[..zone], &rest[zone..])
    } else {
        // The day of the week is optional.
        let s = s.split_once(',').map_or(s, |(_, rest)| rest);
        let mut parts = s.split_whitespace();
        let day: u32 = parts.next()?.parse().ok()?;
        let month = parts.next()?;
        let month = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ]
        .iter()
        .position(|m| month.starts_with(m))?
            + 1;
        let year: u32 = parts.next()?.parse().ok()?;
        let ymd = date::parse_ymd(&format!("{year:04}-{month:02}-{day:02}"))?;
        (i64::from(ymd), parts.next()?, parts.next()?)
    };
    let mut clock = time.split(':');
    let number = |s: &str, max: f64| -> Option<f64> {
        let n: f64 = s.parse().ok()?;
        (0. ..=max).contains(&n).then_some(n)
    };
    let (hours, minutes) = (number(clock.next()?, 23.)?, number(clock.next()?, 59.)?);
    // Seconds are optional, and can have a fraction or be a leap second.
    let seconds = clock.next().map_or(Some(0.), |s| number(s, 60.99))?;
    if clock.next().is_some() {
        return None;
    }
    let millis = ((hours * 60. + minutes) * 60. + seconds) * 1000.;
    Some(day * 86_400_000 + millis as i64 - offset(zone)? * 60_000)
}

/// Minutes east of UTC.
fn offset(zone: &str) -> Option<i64> {
    let sign = match zone.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => {
            // The names RSS allows; the rest are too ambiguous to guess.
            return Some(match zone {
                "Z" | "UT" | "UTC" | "GMT" => 0,
                "EDT" => -4 * 60,
                "EST" | "CDT" => -5 * 60,
                "CST" | "MDT" => -6 * 60,
                "MST" | "PDT" => -7 * 60,
                "PST" => -8 * 60,
                _ => return None,
            });
        }
    };
    let digits = zone[1..].replacen(':', "", 1);
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (hours, minutes) = digits.split_at(2);
    let (hours, minutes): (i64, i64) = (hours.parse().ok()?, minutes.parse().ok()?);
    (hours < 24 && minutes < 60).then_some(sign * (hours * 60 + minutes))
}

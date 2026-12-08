//! Reminder-text removal, for `oracle_text_plain` (what `o:` searches).
//!
//! Reminder text is the parenthesized text in Oracle text: "Flying (This
//! creature can't be blocked except by creatures with flying or reach.)".
//! Scryfall's `o:` ignores it and `fo:` includes it.

use std::borrow::Cow;

/// `text` without reminder text.
///
/// - Every `(…)` span is removed, nested parentheses included ("(… (…) …)").
///   A `(` directly after a letter or digit is *not* reminder text and is
///   kept: "player(s)", "subsection 3.1(4)", "color(s)".
/// - Whitespace left behind is tidied: spaces before the span are dropped,
///   and one space is put back only if the span was between two words
///   ("get {E}{E} (two energy counters), then" → "get {E}{E}, then").
/// - Lines that held only reminder text disappear ("({T}: Add {G}.)" → "").
/// - A span may cross a line break (a few Un-cards and reminder cards).
///   If the text has an unclosed `(` (one known card), spans are instead
///   closed at the end of their line, so the rest of the text survives.
///
/// Returns `text` unchanged (borrowed) when it has no reminder text.
pub fn strip(text: &str) -> Cow<'_, str> {
    if !text.contains('(') {
        return Cow::Borrowed(text);
    }
    match strip_with(text, false) {
        Some(out) => out,
        None => strip_with(text, true).unwrap_or(Cow::Borrowed(text)),
    }
}

/// `None` if a span is still open at the end of the text (only possible
/// when `close_at_eol` is false).
fn strip_with(text: &str, close_at_eol: bool) -> Option<Cow<'_, str>> {
    let mut out = String::with_capacity(text.len());
    let mut depth = 0usize;
    let mut removed = false;
    // Just after a removed span: decides whether a space goes back.
    let mut gap = false;
    let mut prev: Option<char> = None;
    for ch in text.chars() {
        let before = prev;
        prev = Some(ch);
        if depth > 0 {
            match ch {
                '(' => depth += 1,
                ')' => depth -= 1,
                '\n' if close_at_eol => {
                    depth = 0;
                    gap = false;
                    trim_spaces_end(&mut out);
                    out.push('\n');
                }
                _ => {}
            }
            continue;
        }
        if ch == '(' && !before.is_some_and(char::is_alphanumeric) {
            depth = 1;
            removed = true;
            gap = true;
            trim_spaces_end(&mut out);
            continue;
        }
        if gap {
            match ch {
                ' ' | '\t' => continue,
                '\n' => {}
                '.' | ',' | ';' | ':' | '!' | '?' | ')' | '"' | '”' | '’' | '\'' => {}
                _ => {
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push(' ');
                    }
                }
            }
            gap = false;
        }
        out.push(ch);
    }
    if depth > 0 && !close_at_eol {
        return None;
    }
    if !removed {
        return Some(Cow::Borrowed(text));
    }
    // Drop lines left empty and trailing spaces.
    let mut tidy = String::with_capacity(out.len());
    for line in out.split('\n') {
        let line = line.trim_end();
        if line.trim_start().is_empty() {
            continue;
        }
        if !tidy.is_empty() {
            tidy.push('\n');
        }
        tidy.push_str(line);
    }
    Some(Cow::Owned(tidy))
}

fn trim_spaces_end(s: &mut String) {
    let n = s.trim_end_matches([' ', '\t']).len();
    s.truncate(n);
}

#[cfg(test)]
mod tests {
    use super::strip;

    #[test]
    fn strips_reminder_text() {
        let cases = [
            (
                "Flying (This creature can't be blocked except by creatures with flying or reach.)",
                "Flying",
            ),
            ("({T}: Add {G}.)", ""),
            (
                "Flying\nWard {2} (Whenever this creature becomes the target of a spell or ability an opponent controls, counter it unless that player pays {2}.)\nWhen this enters, draw a card.",
                "Flying\nWard {2}\nWhen this enters, draw a card.",
            ),
            (
                "When this creature enters, you get {E}{E} (two energy counters), then you may pay {E}.",
                "When this creature enters, you get {E}{E}, then you may pay {E}.",
            ),
            (
                "You get {E}{E}{E} (three energy counters).",
                "You get {E}{E}{E}.",
            ),
            (
                "Return it to the battlefield (front face up) under your control.",
                "Return it to the battlefield under your control.",
            ),
            // No space before the reminder.
            (
                "Destroy target creature.\nInvestigate.(Create a Clue token.)",
                "Destroy target creature.\nInvestigate.",
            ),
            // Not reminder text: right after a word or number.
            (
                "The player(s) with the most life per subsection 3.1(4) win.",
                "The player(s) with the most life per subsection 3.1(4) win.",
            ),
            // Nested.
            (
                "Deals π damage. (π is a ratio. (It's a smidgen more than 3.))",
                "Deals π damage.",
            ),
            // A span over two lines.
            (
                "(As this Saga enters and after your draw\nstep, add a lore counter.)\nI — Draw a card.",
                "I — Draw a card.",
            ),
            // Inside a quoted ability.
            (
                "It has \"{T}: Add {C}. (It's mana.)\"",
                "It has \"{T}: Add {C}.\"",
            ),
            ("No reminder here.", "No reminder here."),
        ];
        for (text, plain) in cases {
            assert_eq!(strip(text), plain, "{text:?}");
        }
    }

    #[test]
    fn unclosed_paren_closes_at_end_of_line() {
        let text = "Each other player creates a Lander token. (It's an artifact with \"{T}: Search.\"\n(Then planeswalk away from this phenomenon.)\nDraw a card.";
        assert_eq!(
            strip(text),
            "Each other player creates a Lander token.\nDraw a card."
        );
    }
}

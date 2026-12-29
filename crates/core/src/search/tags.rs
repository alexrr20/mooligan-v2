//! Which parts of a query an app can show as tags that are removed as one.

use std::ops::Range;

use super::ast::{Expr, Filter, NumField, RegexField, TextField};
use super::lexer::{Tok, Token, tokenize_prefix};
use super::parser::{dangling_operators_as_words, parse};

/// What a filter is about, to tell tags apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The type line.
    Type,
    /// Colors and mana.
    Color,
    /// Rules and flavor text, names.
    Text,
    /// Mana value, power, prices and other numbers.
    Number,
    /// The printing: set, rarity, artist, date, frame.
    Printing,
    /// Formats, games and `is:`.
    Rule,
    /// How results are shown, and groups of several kinds.
    Other,
}

/// What the tag with this text (one of [`tags`]) is about.
pub fn kind(tag: &str) -> Kind {
    parse(tag).map_or(Kind::Other, |expr| expr_kind(&expr))
}

fn expr_kind(expr: &Expr) -> Kind {
    match expr {
        Expr::Not(inner) => expr_kind(inner),
        Expr::And(all) | Expr::Or(all) => {
            let mut kinds = all.iter().map(expr_kind);
            let first = kinds.next().unwrap_or(Kind::Other);
            if kinds.all(|k| k == first) {
                first
            } else {
                Kind::Other
            }
        }
        Expr::Filter(filter) => filter_kind(filter),
    }
}

fn filter_kind(filter: &Filter) -> Kind {
    match filter {
        Filter::Text { field, .. } => match field {
            TextField::Type => Kind::Type,
            TextField::Oracle | TextField::FullOracle | TextField::Flavor => Kind::Text,
            TextField::Artist => Kind::Printing,
        },
        Filter::Regex { field, .. } => match field {
            RegexField::Type => Kind::Type,
            RegexField::Name | RegexField::Oracle | RegexField::FullOracle | RegexField::Flavor => {
                Kind::Text
            }
        },
        Filter::Name(_) | Filter::ExactName(_) | Filter::Keyword(_) => Kind::Text,
        Filter::Color { .. }
        | Filter::Mana { .. }
        | Filter::Devotion { .. }
        | Filter::Produces { .. } => Kind::Color,
        Filter::Number {
            field: NumField::Artists | NumField::Illustrations,
            ..
        } => Kind::Printing,
        Filter::Number { .. } | Filter::CompareFields { .. } | Filter::ManaValueEven(_) => {
            Kind::Number
        }
        Filter::Year { .. }
        | Filter::Date { .. }
        | Filter::Rarity { .. }
        | Filter::Set(_)
        | Filter::Block(_)
        | Filter::Group(_)
        | Filter::SetType(_)
        | Filter::In(_)
        | Filter::New(_)
        | Filter::Border(_)
        | Filter::Frame(_)
        | Filter::Stamp(_)
        | Filter::Watermark(_)
        | Filter::CollectorNumber { .. }
        | Filter::Lang(_) => Kind::Printing,
        Filter::Game(_) | Filter::Has(_) | Filter::Format { .. } | Filter::Is(_) => Kind::Rule,
        Filter::IncludeExtras | Filter::Option(_) => Kind::Other,
    }
}

/// The byte ranges of the filters in `query`, in order: terms like
/// `t:creature` or `-c:r`, and whole groups that have one, like
/// `(t:elf or t:goblin)`. Only valid ones; names aren't filters. Works on
/// half-typed queries too, up to the part that isn't finished.
pub fn tags(query: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    // Where the current part starts, how deep in parentheses it is, and
    // whether there's a filter in it.
    let mut start = None;
    let mut depth = 0_usize;
    let mut filter = false;
    for t in tokens(query) {
        let from = *start.get_or_insert(t.span.start);
        match t.tok {
            Tok::Neg => continue,
            Tok::LParen => depth += 1,
            Tok::RParen => depth = depth.saturating_sub(1),
            Tok::Term { .. } | Tok::Unique(_) => filter = true,
            Tok::Word(_) | Tok::Exact(_) | Tok::And | Tok::Or => {}
        }
        if depth == 0 {
            let range = from..t.span.end;
            if filter && parse(&query[range.clone()]).is_ok() {
                found.push(range);
            }
            start = None;
            filter = false;
        }
    }
    found
}

/// What to replace in `query` to remove the tag at `tag` (one of [`tags`]):
/// the tag, the space after it, and an `and` or `or` that would be left
/// without one of its sides. And what to replace it with: nothing, or a space
/// if what's around it would become one word.
pub fn removal(query: &str, tag: Range<usize>) -> (Range<usize>, &'static str) {
    let toks = tokens(query);
    let operator = |t: Option<&Token>| t.map(|t| (t.tok.clone(), t.span));
    let left = operator(toks.iter().rfind(|t| t.span.end <= tag.start));
    let right = operator(toks.iter().find(|t| t.span.start >= tag.end));
    let mut range = match (left, right) {
        (Some((Tok::And, l)), _) => l.start..tag.end,
        (_, Some((Tok::And, r))) => tag.start..r.end,
        // The only term of its alternative.
        (Some((Tok::Or, l)), None | Some((Tok::Or, _))) => l.start..tag.end,
        (None, Some((Tok::Or, r))) => tag.start..r.end,
        _ => tag,
    };
    let rest = &query[range.end..];
    range.end += rest.len() - rest.trim_start().len();
    let apart = |c: Option<char>| c.is_none_or(|c| c.is_whitespace() || c == '(' || c == ')');
    let before = query[..range.start].chars().next_back();
    let after = query[range.end..].chars().next();
    let space = match apart(before) || apart(after) {
        true => "",
        false => " ",
    };
    (range, space)
}

fn tokens(query: &str) -> Vec<Token> {
    let (mut toks, _) = tokenize_prefix(query);
    dangling_operators_as_words(&mut toks, query);
    toks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(query: &str) -> Vec<&str> {
        tags(query).into_iter().map(|r| &query[r]).collect()
    }

    #[test]
    fn finds_filters() {
        assert_eq!(
            found(r#"bolt t:creature -c:r o:"draw a card" cmc<=3"#),
            ["t:creature", "-c:r", r#"o:"draw a card""#, "cmc<=3"]
        );
        assert_eq!(
            found("elf (t:elf or -(c:r t:goblin)) r:mythic"),
            ["(t:elf or -(c:r t:goblin))", "r:mythic"]
        );
        assert_eq!(found("t:elf or t:goblin"), ["t:elf", "t:goblin"]);
    }

    #[test]
    fn leaves_the_rest_as_text() {
        for query in [
            "",
            "bolt",
            "!fire",
            "(rin and seri)",
            "nope:1",
            "cmc:x",
            "(t:elf",
            "t:",
            ")",
            "-",
        ] {
            assert_eq!(found(query), [""; 0], "{query}");
        }
        // An unfinished end doesn't hide what's before it.
        assert_eq!(found(r#"t:elf o:"draw a"#), ["t:elf"]);
        assert_eq!(found("t:elf cmc>="), ["t:elf"]);
    }

    #[test]
    fn tells_kinds_apart() {
        for (tag, expected) in [
            ("t:elf", Kind::Type),
            ("-c:r", Kind::Color),
            ("mana:{G}", Kind::Color),
            ("o:flying", Kind::Text),
            ("cmc<=3", Kind::Number),
            ("r:mythic", Kind::Printing),
            ("f:modern", Kind::Rule),
            ("order:usd", Kind::Other),
            ("(t:elf or t:goblin)", Kind::Type),
            ("(t:elf or c:r)", Kind::Other),
        ] {
            assert_eq!(kind(tag), expected, "{tag}");
        }
    }

    #[test]
    fn removes_a_filter() {
        for (query, tag, rest) in [
            ("t:elf", "t:elf", ""),
            ("bolt t:elf c:r", "t:elf", "bolt c:r"),
            ("bolt t:elf ", "t:elf", "bolt "),
            ("t:elf or c:r", "t:elf", "c:r"),
            ("t:elf or c:r", "c:r", "t:elf "),
            ("bolt or c:r t:elf", "c:r", "bolt or t:elf"),
            ("t:elf c:r or bolt", "c:r", "t:elf or bolt"),
            ("a or c:r or b", "c:r", "a or b"),
            ("a and c:r or b", "c:r", "a or b"),
            ("c:r and b", "c:r", "b"),
            ("a -c:r b", "-c:r", "a b"),
            ("bolt(t:elf)ice", "(t:elf)", "bolt ice"),
            ("bolt(t:elf) ice", "(t:elf)", "bolt ice"),
            ("bolt (t:elf)ice", "(t:elf)", "bolt ice"),
            ("bolt(t:elf)and ice", "(t:elf)", "bolt ice"),
            ("bolt(t:elf)(a b)", "(t:elf)", "bolt(a b)"),
            ("bolt(t:elf)", "(t:elf)", "bolt"),
        ] {
            let at = query.find(tag).unwrap();
            let mut left = query.to_string();
            let (range, with) = removal(query, at..at + tag.len());
            left.replace_range(range, with);
            assert_eq!(left, rest, "{query} without {tag}");
        }
    }
}

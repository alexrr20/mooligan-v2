//! Scryfall-flavored regular expressions (`o:/^{T}:/`, `name:/\bizzet\b/`).
//!
//! Scryfall's rules (see its "Regular Expressions" help page): always
//! case-insensitive, multiline (`^`/`$` match at line breaks), `.` does not
//! match `\n`, lookarounds supported, backreferences not, `\/` is a literal
//! slash, plus shorthand extensions: `~` (the card's name, or "this spell"),
//! `\sm` (any mana symbol), `\sc` (colored mana symbol), `\ss` (any card
//! symbol), `\smr` (repeated mana symbol), `\smh` (hybrid symbol), `\smp`
//! (Phyrexian symbol), `\spt` (X/X power/toughness), `\spp` (+X/+X),
//! `\smm` (-X/-X).
//!
//! The pattern is translated to [`fancy_regex`] syntax by a small scanner
//! that knows about escapes and bracket expressions, so `\\sm` (an escaped
//! backslash, then `sm`), `\~` and `[~]` are left alone. Other differences
//! from fancy-regex that the scanner smooths over, to follow Scryfall's
//! POSIX-like flavor:
//! - `{` / `}` that don't form a valid quantifier are literal (`^{T}:`).
//! - An escaped letter that isn't a known escape is the letter itself
//!   (`\k` is `k`); only `\d \D \w \W \s \S \b \B \n \t \r \f \v \uHHHH
//!   \xHH \p{..} \P{..} \A \z` keep their regex meaning.
//! - Escaped punctuation is always literal (`\<` is `<`, not a word boundary).
//! - Backreferences (`\1`, `\k<name>`, `(?P=name)`) are rejected.
//! - `[` inside a bracket expression is literal (except `[:alpha:]` classes),
//!   and `&`/`~` there never start a set operation.
//!
//! `~` stands for the card's name (escaped) *or* the words "this spell",
//! which is how Oracle text refers to some cards from their own text.
//! Legendary short names ("Urza" for "Urza, Lord High Artificer") are not
//! handled.

/// Mana symbol contents (inside the braces): numbers, single symbols,
/// half mana, hybrids, Phyrexian and hybrid Phyrexian.
const MANA_INNER: &str = r"\d+|[wubrgcxyzsp½∞]|h[wubrg]|[wubrgc2]/[wubrgp]|[wubrg]/[wubrg]/p";
const SC: &str = r"\{(?:h?[wubrg]|[wubrg2c]/[wubrg](?:/p)?|[wubrg]/p)\}";
const SS: &str = r"\{[^{}\n]+\}";
const SMH: &str = r"\{(?:[wubrg]/[wubrg](?:/p)?|[2c]/[wubrg])\}";
const SMP: &str = r"\{(?:p|[wubrgc]/p|[wubrg]/[wubrg]/p)\}";
const SPT: &str = r"(?<![\w+*\-−])(?:\d+|x|\*)/(?:\d+|x|\*)";
const SPP: &str = r"\+(?:\d+|x)/\+(?:\d+|x)";
const SMM: &str = r"[\-−](?:\d+|x)/[\-−](?:\d+|x)";

/// Escaped letters that keep their regex meaning; any other escaped letter
/// is literal.
const PASS_THROUGH: &str = "dDwWsSbBntrfvuxpPAz";

/// Build the regex for `pattern` (as stored in [`super::ast::Filter::Regex`]).
/// `card_name` is what `~` stands for; `None` validates the pattern with a
/// placeholder name. Errors are user-facing messages.
pub fn build(pattern: &str, card_name: Option<&str>) -> Result<fancy_regex::Regex, String> {
    let translated = translate(pattern, card_name)?;
    fancy_regex::Regex::new(&format!("(?im){translated}"))
        .map_err(|e| format!("invalid regular expression: {e}"))
}

/// Scryfall pattern → fancy-regex pattern (without the `(?im)` flags).
pub(crate) fn translate(pattern: &str, card_name: Option<&str>) -> Result<String, String> {
    if pattern.is_empty() {
        return Err("empty regular expression".into());
    }
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len() * 2);
    let mut in_class = false;
    let mut repeats = 0usize;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match c {
            '\\' => {
                let Some(n) = next else {
                    return Err("regular expression ends with a lone '\\'".into());
                };
                if !in_class
                    && n == 's'
                    && let Some((len, ext)) = extension(&chars[i + 2..])
                {
                    match ext {
                        Ext::Mana => out.push_str(&format!("(?:\\{{(?:{MANA_INNER})\\}})")),
                        // A unique group name per use.
                        Ext::Repeated => {
                            out.push_str(&format!(
                                "(?:(?<scrollrackSmr{repeats}>\\{{(?:{MANA_INNER})\\}})\\k<scrollrackSmr{repeats}>)"
                            ));
                            repeats += 1;
                        }
                        Ext::Fixed(expansion) => {
                            out.push_str("(?:");
                            out.push_str(expansion);
                            out.push(')');
                        }
                    }
                    i += 2 + len;
                    continue;
                }
                if n.is_ascii_digit() {
                    return Err(if n == '0' {
                        "'\\0' isn't supported in regular expressions".into()
                    } else {
                        format!("backreferences like '\\{n}' aren't supported")
                    });
                }
                if n == 'k' && !in_class && matches!(chars.get(i + 2), Some('<' | '\'' | '{')) {
                    return Err("backreferences like '\\k<name>' aren't supported".into());
                }
                if n.is_ascii_alphabetic() {
                    if PASS_THROUGH.contains(n) {
                        out.push('\\');
                    }
                    out.push(n);
                } else {
                    out.push_str(&fancy_regex::escape(&n.to_string()));
                }
                i += 2;
            }
            '~' if !in_class => {
                let name = card_name.unwrap_or("~");
                out.push_str("(?:");
                out.push_str(&fancy_regex::escape(name));
                out.push_str("|this spell)");
                i += 1;
            }
            '[' if !in_class => {
                in_class = true;
                out.push('[');
                i += 1;
                if chars.get(i) == Some(&'^') {
                    out.push('^');
                    i += 1;
                }
                // A leading `]` is a literal.
                if chars.get(i) == Some(&']') {
                    out.push_str("\\]");
                    i += 1;
                }
            }
            '[' => {
                // `[:alpha:]` inside a bracket expression; any other `[` is literal.
                if next == Some(':')
                    && let Some(end) = find_seq(&chars, i + 2, &[':', ']'])
                {
                    out.extend(&chars[i..end + 2]);
                    i = end + 2;
                } else {
                    out.push_str("\\[");
                    i += 1;
                }
            }
            ']' if in_class => {
                in_class = false;
                out.push(']');
                i += 1;
            }
            '&' | '~' if in_class => {
                out.push('\\');
                out.push(c);
                i += 1;
            }
            '-' if in_class && next == Some('-') => {
                out.push_str("\\-");
                i += 1;
            }
            '{' if !in_class => {
                // Not after `(`, `|` or `^`: `^{T}`, `^{2}` are literal costs.
                let quantifiable = !out.is_empty() && !out.ends_with(['(', '|', '^']);
                match quantifier_len(&chars[i..]) {
                    Some(len) if quantifiable => {
                        out.extend(&chars[i..i + len]);
                        i += len;
                    }
                    _ => {
                        out.push_str("\\{");
                        i += 1;
                    }
                }
            }
            '}' if !in_class => {
                out.push_str("\\}");
                i += 1;
            }
            '(' if !in_class && chars[i..].starts_with(&['(', '?', 'P', '=']) => {
                return Err("backreferences like '(?P=name)' aren't supported".into());
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    Ok(out)
}

enum Ext {
    /// `\sm`.
    Mana,
    /// `\smr`.
    Repeated,
    Fixed(&'static str),
}

/// Scryfall extension after `\s`: (chars consumed after `\s`, expansion).
fn extension(rest: &[char]) -> Option<(usize, Ext)> {
    let two: String = rest.iter().take(2).collect();
    let fixed = match two.as_str() {
        "mr" => return Some((2, Ext::Repeated)),
        "mh" => SMH,
        "mp" => SMP,
        "mm" => SMM,
        "pt" => SPT,
        "pp" => SPP,
        _ => {
            return match rest.first() {
                Some('m') => Some((1, Ext::Mana)),
                Some('c') => Some((1, Ext::Fixed(SC))),
                Some('s') => Some((1, Ext::Fixed(SS))),
                _ => None,
            };
        }
    };
    Some((2, Ext::Fixed(fixed)))
}

/// Length of a `{n}`, `{n,}`, `{n,m}` or `{,m}` quantifier at the start of `s`.
fn quantifier_len(s: &[char]) -> Option<usize> {
    let close = s.iter().position(|&c| c == '}')?;
    let inner = &s[1..close];
    let digits = inner.iter().filter(|c| c.is_ascii_digit()).count();
    let commas = inner.iter().filter(|&&c| c == ',').count();
    let ok = digits > 0 && commas <= 1 && digits + commas == inner.len();
    ok.then_some(close + 1)
}

fn find_seq(chars: &[char], from: usize, seq: &[char]) -> Option<usize> {
    (from..chars.len()).find(|&j| chars[j..].starts_with(seq))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(pattern: &str, text: &str) -> bool {
        build(pattern, None)
            .unwrap_or_else(|e| panic!("{pattern}: {e}"))
            .is_match(text)
            .unwrap()
    }

    fn named(pattern: &str, name: &str, text: &str) -> bool {
        build(pattern, Some(name)).unwrap().is_match(text).unwrap()
    }

    #[test]
    fn flags() {
        // Case-insensitive.
        assert!(matches("FLYING", "Flying"));
        // Multiline anchors.
        assert!(matches("^draw a card", "Flying\nDraw a card."));
        assert!(matches(r"flying$", "Flying\nVigilance"));
        // `.` doesn't cross lines; `(.|\n)` does.
        assert!(!matches("flying.vigilance", "Flying\nVigilance"));
        assert!(matches(r"flying(.|\n)vigilance", "Flying\nVigilance"));
        // Unicode-aware `.`.
        assert!(matches("^.ther$", "Æther"));
        // Lookarounds.
        assert!(matches(r"\b(?<!s)orc", "an orc"));
        assert!(!matches(r"\b(?<!s)orc\b", "sorcery"));
        assert!(matches(r"draw(?! a)", "draws two"));
    }

    #[test]
    fn scryfall_examples() {
        assert!(matches(r"^{T}:", "{T}: Add {G}."));
        assert!(!matches(r"^{T}:", "{1}, {T}: Draw a card."));
        assert!(matches(
            r"artifact (\w* )?token",
            "create a Treasure artifact token"
        ));
        assert!(matches(r"\b(orc|orcs)\b", "Orcs attack"));
        assert!(!matches(r"\b(orc|orcs)\b", "Sorcery"));
        assert!(matches(r"^\w+ling$", "Thornling"));
        assert!(matches(r"\bizzet\b", "Izzet Guildmage"));
        assert!(!matches(r"\bizzet\b", "Mizzet"));
    }

    #[test]
    fn braces_and_quantifiers() {
        assert!(matches(r"a{2}", "baab"));
        assert!(!matches(r"a{3}", "baab"));
        assert!(matches(r"a{1,}b", "aab"));
        assert!(matches(r"{2}{W}", "{2}{W}{W}"));
        assert!(matches(r"\{T\}", "{T}"));
        assert!(matches(r"x{y", "x{y"));
        assert!(matches(r"(a|{b})", "{b}"));
        assert!(matches(r"^{2}:", "{2}: Draw a card."));
    }

    #[test]
    fn mana_symbols() {
        for sym in [
            "{G}", "{2}", "{10}", "{X}", "{C}", "{S}", "{W/U}", "{2/G}", "{R/P}", "{G/W/P}",
            "{HW}", "{½}", "{∞}", "{C/W}",
        ] {
            assert!(matches(r"^\sm$", sym), "\\sm {sym}");
        }
        assert!(!matches(r"\sm", "{T}"));
        assert!(!matches(r"\sm", "{Q}"));
        assert!(!matches(r"\sm", "{E}"));
    }

    #[test]
    fn colored_symbols() {
        for sym in ["{G}", "{W/U}", "{2/G}", "{R/P}", "{G/W/P}", "{HR}"] {
            assert!(matches(r"^\sc$", sym), "\\sc {sym}");
        }
        for sym in ["{2}", "{C}", "{X}", "{S}", "{T}"] {
            assert!(!matches(r"\sc", sym), "\\sc {sym}");
        }
    }

    #[test]
    fn any_symbol() {
        for sym in ["{T}", "{Q}", "{E}", "{CHAOS}", "{G}", "{PW}"] {
            assert!(matches(r"^\ss$", sym), "\\ss {sym}");
        }
        assert!(!matches(r"\ss", "{}"));
        assert!(!matches(r"\ss", "T"));
    }

    #[test]
    fn repeated_symbols() {
        assert!(matches(r"\smr", "{G}{G}"));
        assert!(matches(r"\smr", "{1}{U/B}{u/b}"));
        assert!(!matches(r"\smr", "{G}{U}"));
        assert!(!matches(r"\smr", "{G}"));
        // Several uses get distinct groups.
        assert!(matches(r"\smr.*\smr", "{G}{G} and {R}{R}"));
        assert!(!matches(r"^\smr\smr$", "{G}{G}{R}{U}"));
    }

    #[test]
    fn hybrid_and_phyrexian() {
        for sym in ["{W/U}", "{2/G}", "{G/W/P}", "{C/W}"] {
            assert!(matches(r"^\smh$", sym), "\\smh {sym}");
        }
        for sym in ["{R/P}", "{G}", "{2}"] {
            assert!(!matches(r"\smh", sym), "\\smh {sym}");
        }
        for sym in ["{P}", "{W/P}", "{G/W/P}"] {
            assert!(matches(r"^\smp$", sym), "\\smp {sym}");
        }
        for sym in ["{W/U}", "{G}", "{2/G}"] {
            assert!(!matches(r"\smp", sym), "\\smp {sym}");
        }
    }

    #[test]
    fn power_toughness() {
        assert!(matches(r"\spt", "Create a 3/3 green Elephant"));
        assert!(matches(r"\spt", "an X/X creature"));
        assert!(matches(r"\spt", "base power and toughness */*"));
        assert!(!matches(r"\spt", "gets +1/+1"));
        assert!(!matches(r"\spt", "gets -2/-2"));
        assert!(matches(r"\spp", "gets +1/+1"));
        assert!(matches(r"\spp", "gets +X/+X"));
        assert!(!matches(r"\spp", "gets +1/-1"));
        assert!(!matches(r"\spp", "a 2/2"));
        assert!(matches(r"\smm", "gets -2/-2"));
        assert!(matches(r"\smm", "gets −X/−X"));
        assert!(!matches(r"\smm", "gets +2/+2"));
    }

    #[test]
    fn plain_whitespace_class_still_works() {
        // `\s` followed by something that isn't an extension.
        assert!(matches(r"a\sb", "a b"));
        assert!(matches(r"draw\s+a", "draw  a"));
        // `\S` is not an extension prefix.
        assert!(matches(r"\Sm", "am"));
    }

    #[test]
    fn escaped_backslash_is_not_an_extension() {
        let t = translate(r"\\sm", None).unwrap();
        assert_eq!(t, r"\\sm");
        assert!(matches(r"\\sm", r"a\sm"));
        assert!(!matches(r"\\sm", "{G}"));
        // `\\` then `\sm` is an extension.
        assert!(matches(r"\\\sm", r"\{G}"));
    }

    #[test]
    fn extensions_are_not_expanded_in_brackets() {
        assert_eq!(translate(r"[\sm]", None).unwrap(), r"[\sm]");
        assert!(matches(r"^[\sm]+$", "m m"));
        assert_eq!(translate("[~]", None).unwrap(), r"[\~]");
        assert!(matches("[~]", "~"));
    }

    #[test]
    fn tilde_is_the_card_name_or_this_spell() {
        assert!(named(
            "~ enters tapped",
            "Tapland",
            "Tapland enters tapped."
        ));
        assert!(named(
            "^~ deals",
            "Fire (Test)",
            "Fire (Test) deals 2 damage"
        ));
        assert!(!named(
            "^~ deals",
            "Fire (Test)",
            "Fire Test deals 2 damage"
        ));
        assert!(named("~ costs", "Bolt", "This spell costs {1} less"));
        assert!(!named("~ enters", "Tapland", "Other enters"));
        // Escaped tilde is literal.
        assert!(named(r"\~", "Bolt", "~"));
        assert!(!named(r"\~", "Bolt", "Bolt"));
        // Validation without a name.
        assert!(build("~ attacks", None).is_ok());
    }

    #[test]
    fn escapes() {
        // Escaped punctuation is literal, including `<` / `>`.
        assert!(matches(r"\<b\>", "<b>"));
        assert!(matches(r"\.", "."));
        assert!(!matches(r"\.", "a"));
        // Unknown escaped letters are literal.
        assert!(matches(r"\k\q", "kq"));
        // `\uHHHH`, `\d`, `\n`.
        assert!(matches(r"\u00e6", "æ"));
        assert!(matches(r"\d\d", "12"));
        assert!(matches(r"a\nb", "a\nb"));
        // `/` (unescaped by the lexer) is literal.
        assert!(matches(r"1/1", "a 1/1"));
    }

    #[test]
    fn brackets() {
        assert!(matches("[kf]ire", "fire"));
        assert!(matches("[^kf]ire", "dire"));
        assert!(!matches("^[^kf]ire", "fire"));
        assert!(matches("[]a]", "]"));
        assert!(matches("[[]", "["));
        assert!(matches("[[:digit:]]", "5"));
        assert!(matches("[a&&b]", "&"));
        assert!(matches("[f-k]", "g"));
    }

    #[test]
    fn rejected() {
        for p in [
            r"(a)\1",
            r"(?<x>a)\k<x>",
            r"(?P<x>a)(?P=x)",
            r"\0",
            "a\\",
            "(",
            "[a",
            "a**",
            "",
        ] {
            assert!(build(p, None).is_err(), "{p:?} should be rejected");
        }
        assert!(build(r"(a)\1", None).unwrap_err().contains("backreference"));
    }
}

//! Parser tests: query text → [`Expr`]. (Search tests against a catalog are
//! in `tests.rs`.)

use super::ast::*;
use super::*;
use crate::model::color::{B, U, W};
use crate::model::format;

fn f(filter: Filter) -> Expr {
    Expr::Filter(filter)
}

fn name(s: &str) -> Expr {
    f(Filter::Name(s.into()))
}

fn not(e: Expr) -> Expr {
    Expr::Not(Box::new(e))
}

fn err(q: &str) -> ParseError {
    match parse(q) {
        Err(e) => e,
        Ok(e) => panic!("{q:?} parsed as {e:?}"),
    }
}

#[test]
fn implicit_and_binds_tighter_than_or() {
    assert_eq!(
        parse("a b or c").unwrap(),
        Expr::Or(vec![Expr::And(vec![name("a"), name("b")]), name("c")])
    );
    assert_eq!(
        parse("a OR b c").unwrap(),
        Expr::Or(vec![name("a"), Expr::And(vec![name("b"), name("c")])])
    );
    assert_eq!(
        parse("a or b or c").unwrap(),
        Expr::Or(vec![name("a"), name("b"), name("c")])
    );
    assert_eq!(
        parse("a and b").unwrap(),
        Expr::And(vec![name("a"), name("b")])
    );
}

#[test]
fn parentheses_override_precedence() {
    assert_eq!(
        parse("a (b or c)").unwrap(),
        Expr::And(vec![name("a"), Expr::Or(vec![name("b"), name("c")])])
    );
    assert_eq!(parse("((a))").unwrap(), name("a"));
}

#[test]
fn negation() {
    assert_eq!(parse("-a").unwrap(), not(name("a")));
    assert_eq!(parse("--a").unwrap(), not(not(name("a"))));
    assert_eq!(
        parse("-(a or b) c").unwrap(),
        Expr::And(vec![not(Expr::Or(vec![name("a"), name("b")])), name("c")])
    );
    assert_eq!(
        parse("-t:elf").unwrap(),
        not(f(Filter::Text {
            field: TextField::Type,
            value: "elf".into()
        }))
    );
    // `not:` is negated `is:`.
    assert_eq!(parse("not:dfc").unwrap(), not(f(Filter::Is(IsFlag::Dfc))));
    // A dash inside a word is not negation.
    assert_eq!(parse("half-elf").unwrap(), name("halfelf"));
}

#[test]
fn quoting_and_exact_names() {
    assert_eq!(parse(r#""lightning bolt""#).unwrap(), name("lightningbolt"));
    assert_eq!(
        parse(r#"!"Fire // Ice""#).unwrap(),
        f(Filter::ExactName("fireice".into()))
    );
    assert_eq!(
        parse("!fire ice").unwrap(),
        Expr::And(vec![f(Filter::ExactName("fire".into())), name("ice")])
    );
    assert_eq!(
        parse(r#"o:"draw a card""#).unwrap(),
        f(Filter::Text {
            field: TextField::Oracle,
            value: "draw a card".into()
        })
    );
    // Quoted `or` is a word.
    assert_eq!(
        parse(r#"a "or" b"#).unwrap(),
        Expr::And(vec![name("a"), name("or"), name("b")])
    );
}

#[test]
fn keys_and_values_are_case_insensitive() {
    assert_eq!(
        parse("T:Elf").unwrap(),
        f(Filter::Text {
            field: TextField::Type,
            value: "Elf".into()
        })
    );
    assert_eq!(
        parse("C:WU").unwrap(),
        f(Filter::Color {
            field: ColorField::Colors,
            op: Op::Colon,
            value: ColorValue::Mask(W | U)
        })
    );
    assert_eq!(parse("S:LEA").unwrap(), f(Filter::Set("lea".into())));
    assert_eq!(
        parse("R:Mythic").unwrap(),
        f(Filter::Rarity {
            op: Op::Colon,
            value: Rarity::Mythic
        })
    );
    assert_eq!(
        parse("F:EDH").unwrap(),
        f(Filter::Format {
            legality: Legality::Legal,
            format: format::bit("commander").unwrap()
        })
    );
    assert_eq!(parse("IS:DFC").unwrap(), f(Filter::Is(IsFlag::Dfc)));
}

#[test]
fn names_are_folded() {
    assert_eq!(parse("ÆTHER").unwrap(), name("aether"));
    assert_eq!(parse(r#""Lim-Dûl's""#).unwrap(), name("limduls"));
    assert_eq!(parse("y'shtola").unwrap(), name("yshtola"));
    assert_eq!(err("'").offset, 0);
    assert_eq!(err("// ,").offset, 0);
    assert_eq!(parse("fire // ice").unwrap(), parse("fire ice").unwrap());
    assert_eq!(parse("(//) or bolt").unwrap_err().offset, 1);
    assert_eq!(parse("name:Jötun").unwrap(), name("jotun"));
    assert_eq!(
        parse("!Æther").unwrap(),
        f(Filter::ExactName("aether".into()))
    );
    // A lone combining mark folds to nothing.
    assert_eq!(err("\u{301}").offset, 0);
    assert_eq!(err("!\u{301}").offset, 0);
}

#[test]
fn formats_come_from_the_model() {
    for (i, key) in format::ALL.iter().enumerate() {
        assert_eq!(
            parse(&format!("banned:{key}")).unwrap(),
            f(Filter::Format {
                legality: Legality::Banned,
                format: 1 << i
            }),
        );
    }
    assert_eq!(
        parse("restricted:PDH").unwrap(),
        f(Filter::Format {
            legality: Legality::Restricted,
            format: format::bit("paupercommander").unwrap()
        })
    );
    let e = err("t:elf legal:vintge");
    assert_eq!((e.offset, e.len), (12, 6), "{e}");
    assert!(e.message.contains("vintge"), "{e}");
}

#[test]
fn comparators() {
    let num = |field, op, value| f(Filter::Number { field, op, value });
    assert_eq!(parse("cmc>=3").unwrap(), num(NumField::Cmc, Op::Ge, 3.0));
    assert_eq!(parse("mv<2").unwrap(), num(NumField::Cmc, Op::Lt, 2.0));
    assert_eq!(
        parse("pow!=1.5").unwrap(),
        num(NumField::Power, Op::Ne, 1.5)
    );
    assert_eq!(
        parse("tou>-1").unwrap(),
        num(NumField::Toughness, Op::Gt, -1.0)
    );
    assert_eq!(parse("usd<=0.5").unwrap(), num(NumField::Usd, Op::Le, 0.5));
    assert_eq!(parse("loy=3").unwrap(), num(NumField::Loyalty, Op::Eq, 3.0));
    assert_eq!(
        parse("def>=5").unwrap(),
        num(NumField::Defense, Op::Ge, 5.0)
    );
    assert_eq!(
        parse("defense<4").unwrap(),
        num(NumField::Defense, Op::Lt, 4.0)
    );
    assert_eq!(
        parse("year>2019").unwrap(),
        f(Filter::Year {
            op: Op::Gt,
            value: 2019
        })
    );
    assert_eq!(
        parse("r>=r").unwrap(),
        f(Filter::Rarity {
            op: Op::Ge,
            value: Rarity::Rare
        })
    );
    assert_eq!(
        parse("id<=esper").unwrap(),
        f(Filter::Color {
            field: ColorField::Identity,
            op: Op::Le,
            value: ColorValue::Mask(W | U | B)
        })
    );
    assert_eq!(
        parse("c:m").unwrap(),
        f(Filter::Color {
            field: ColorField::Colors,
            op: Op::Colon,
            value: ColorValue::Multicolor
        })
    );
    assert_eq!(
        parse("ci:colorless").unwrap(),
        f(Filter::Color {
            field: ColorField::Identity,
            op: Op::Colon,
            value: ColorValue::Mask(0)
        })
    );
}

#[test]
fn error_offsets() {
    // Missing value: points just past the operator.
    let e = err("t:elf cmc>=");
    assert_eq!((e.offset, e.len), (11, 0), "{e}");
    assert!(e.message.contains("cmc>="), "{e}");

    let e = err("cmc>=x");
    assert_eq!((e.offset, e.len), (5, 1), "{e}");

    let e = err("t:elf c:xyz");
    assert_eq!((e.offset, e.len), (8, 3), "{e}");
    assert!(e.message.contains("xyz"));

    let e = err(r#"bolt "lightning"#);
    assert_eq!((e.offset, e.len), (5, 10), "{e}");
    assert!(e.message.contains("quote"));

    let e = err(r#"o:"draw"#);
    assert_eq!(e.offset, 2, "{e}");

    let e = err("a (b or c");
    assert_eq!((e.offset, e.len), (2, 1), "{e}");
    assert!(e.message.contains("unclosed"));

    let e = err("a b)");
    assert_eq!((e.offset, e.len), (3, 1), "{e}");

    let e = err("t:elf foo:bar");
    assert_eq!((e.offset, e.len), (6, 3), "{e}");
    assert!(e.message.contains("foo"));

    let e = err("is:banana");
    assert_eq!((e.offset, e.len), (3, 6), "{e}");

    let e = err("f:notaformat");
    assert_eq!(e.offset, 2, "{e}");

    let e = err("t>elf");
    assert_eq!((e.offset, e.len), (1, 1), "{e}");

    let e = err("r>special");
    assert_eq!(e.offset, 1, "{e}");

    let e = err("c<m");
    assert_eq!(e.offset, 1, "{e}");

    let e = err("include:everything");
    assert_eq!(e.offset, 8, "{e}");
}

#[test]
fn dangling_and_or_are_name_words() {
    let name = |w: &str| Expr::Filter(Filter::Name(w.into()));
    assert_eq!(
        parse("rin and").unwrap(),
        Expr::And(vec![name("rin"), name("and")])
    );
    assert_eq!(
        parse("or a").unwrap(),
        Expr::And(vec![name("or"), name("a")])
    );
    assert_eq!(
        parse("a OR").unwrap(),
        Expr::And(vec![name("a"), name("or")])
    );
    assert_eq!(parse("and").unwrap(), name("and"));
    assert_eq!(
        parse("a or or b").unwrap(),
        Expr::Or(vec![name("a"), Expr::And(vec![name("or"), name("b")])])
    );
    assert_eq!(
        parse("(x and)").unwrap(),
        Expr::And(vec![name("x"), name("and")])
    );
    // Between two terms they're still operators.
    assert_eq!(
        parse("a and b").unwrap(),
        Expr::And(vec![name("a"), name("b")])
    );
    assert_eq!(
        parse("a or b").unwrap(),
        Expr::Or(vec![name("a"), name("b")])
    );
}

#[test]
fn structural_errors() {
    assert_eq!(err("").offset, 0);
    assert_eq!(err("   ").offset, 0);
    assert_eq!(err("a ()").offset, 2);
    assert_eq!(err("a -").offset, 2);
    assert_eq!(err("a - b").offset, 2);
    assert_eq!(err("!").offset, 0);
    assert_eq!(err(r#""""#).offset, 0);
    assert_eq!(err("year:abc").offset, 5);
    assert_eq!(err("cmc:inf").offset, 4);
    assert_eq!(err("cn>12a").offset, 3);
}

#[test]
fn error_offsets_are_bytes() {
    // "Æ" is two bytes.
    let e = err("Æther c:q");
    assert_eq!(e.offset, 9);
}

// ---------------------------------------------------------------------------
// Full Scryfall syntax.

use crate::mana::ManaCost;
use crate::model::color::{self as col, G, R};

fn p(q: &str) -> Expr {
    parse(q).unwrap_or_else(|e| panic!("{q:?}: {e}"))
}

fn one(q: &str) -> Filter {
    match p(q) {
        Expr::Filter(f) => f,
        e => panic!("{q:?} parsed as {e:?}"),
    }
}

fn and(items: Vec<Expr>) -> Expr {
    Expr::And(items)
}

fn text(field: TextField, value: &str) -> Expr {
    f(Filter::Text {
        field,
        value: value.into(),
    })
}

fn color(field: ColorField, op: Op, value: ColorValue) -> Expr {
    f(Filter::Color { field, op, value })
}

fn num(field: NumField, op: Op, value: f64) -> Expr {
    f(Filter::Number { field, op, value })
}

fn is(flag: IsFlag) -> Expr {
    f(Filter::Is(flag))
}

fn set(code: &str) -> Expr {
    f(Filter::Set(code.into()))
}

fn opt(o: QueryOption) -> Expr {
    f(Filter::Option(o))
}

fn regex(field: RegexField, pattern: &str) -> Expr {
    f(Filter::Regex {
        field,
        pattern: pattern.into(),
    })
}

fn cost(s: &str) -> ManaCost {
    ManaCost::parse_query(s).unwrap()
}

fn fmt(legality: Legality, name: &str) -> Expr {
    f(Filter::Format {
        legality,
        format: format::bit(name).unwrap(),
    })
}

fn span(q: &str) -> (usize, usize) {
    let e = err(q);
    (e.offset, e.len)
}

#[test]
fn key_aliases() {
    let same = [
        ("name:bolt", "name:bolt"),
        ("t:elf", "type:elf"),
        ("o:draw", "oracle:draw"),
        ("fo:draw", "fulloracle:draw"),
        ("ft:mishra", "flavor:mishra"),
        ("a:avon", "artist:avon"),
        ("kw:flying", "keyword:flying"),
        ("wm:orzhov", "watermark:orzhov"),
        ("c:r", "color:r"),
        ("id:r", "identity:r"),
        ("id:r", "ci:r"),
        ("m:2WW", "mana:2WW"),
        ("mv=3", "cmc=3"),
        ("mv=3", "manavalue=3"),
        ("pow=3", "power=3"),
        ("tou=3", "toughness=3"),
        ("pt=3", "powtou=3"),
        ("loy=3", "loyalty=3"),
        ("def=3", "defense=3"),
        ("edhrec<10", "edhrecrank<10"),
        ("r:rare", "rarity:rare"),
        ("s:war", "set:war"),
        ("s:war", "e:war"),
        ("s:war", "edition:war"),
        ("b:wwk", "block:wwk"),
        ("g:fin", "group:fin"),
        ("cn:12", "number:12"),
        ("f:modern", "format:modern"),
        ("f:modern", "legal:modern"),
        ("lang:ja", "language:ja"),
        ("order:name", "sort:name"),
    ];
    for (a, b) in same {
        assert_eq!(p(a), p(b), "{a} vs {b}");
    }
}

#[test]
fn text_fields() {
    assert_eq!(p("o:draw"), text(TextField::Oracle, "draw"));
    assert_eq!(
        p(r#"o:"~ enters tapped""#),
        text(TextField::Oracle, "~ enters tapped")
    );
    assert_eq!(p("fo:scry"), text(TextField::FullOracle, "scry"));
    assert_eq!(p("ft:mishra"), text(TextField::Flavor, "mishra"));
    assert_eq!(p(r#"a:"proce""#), text(TextField::Artist, "proce"));
    assert_eq!(p("t:legend"), text(TextField::Type, "legend"));
    assert_eq!(one("kw:Flying"), Filter::Keyword("Flying".into()));
    assert_eq!(one("wm:Orzhov"), Filter::Watermark("orzhov".into()));
    assert_eq!(one("has:indicator"), Filter::Has(HasFlag::Indicator));
    assert_eq!(one("has:watermark"), Filter::Has(HasFlag::Watermark));
    assert_eq!(span("has:banana"), (4, 6));
    assert_eq!(span("o>draw").0, 1);
}

#[test]
fn regexes() {
    assert_eq!(p("o:/^{T}:/"), regex(RegexField::Oracle, "^{T}:"));
    assert_eq!(
        p(r"name:/\bizzet\b/"),
        regex(RegexField::Name, r"\bizzet\b")
    );
    assert_eq!(p("t:/^legendary/"), regex(RegexField::Type, "^legendary"));
    assert_eq!(p("type:/elf/"), regex(RegexField::Type, "elf"));
    assert_eq!(p("oracle:/a/"), regex(RegexField::Oracle, "a"));
    assert_eq!(p(r"fo:/\(.*\)/"), regex(RegexField::FullOracle, r"\(.*\)"));
    assert_eq!(p("fulloracle:/x/"), regex(RegexField::FullOracle, "x"));
    assert_eq!(p("ft:/^\"/"), regex(RegexField::Flavor, "^\""));
    assert_eq!(p("flavor:/x/"), regex(RegexField::Flavor, "x"));
    assert_eq!(p(r"o:/\spp/"), regex(RegexField::Oracle, r"\spp"));
    // `\/` is unescaped; spaces and parentheses stay in the pattern.
    assert_eq!(p(r"o:/1\/1/"), regex(RegexField::Oracle, "1/1"));
    assert_eq!(
        p(r"oracle:/artifact (\w* )?token/"),
        regex(RegexField::Oracle, r"artifact (\w* )?token")
    );
    assert_eq!(
        p(r"(o:/a b/ or t:elf) -name:/x/"),
        and(vec![
            Expr::Or(vec![
                regex(RegexField::Oracle, "a b"),
                text(TextField::Type, "elf")
            ]),
            not(regex(RegexField::Name, "x")),
        ])
    );
    assert_eq!(
        p(r"o:/\b(orc|orcs)\b/ or name:/\b(orc|orcs)\b/ or ft:/\b(orc|orcs)\b/"),
        Expr::Or(vec![
            regex(RegexField::Oracle, r"\b(orc|orcs)\b"),
            regex(RegexField::Name, r"\b(orc|orcs)\b"),
            regex(RegexField::Flavor, r"\b(orc|orcs)\b"),
        ])
    );
}

#[test]
fn regex_errors() {
    // Invalid pattern: the whole `/…/` is underlined.
    let e = err("t:elf o:/(abc/");
    assert_eq!((e.offset, e.len), (8, 6), "{e}");
    let e = err(r"o:/(a)\1/");
    assert_eq!((e.offset, e.len), (2, 7), "{e}");
    assert!(e.message.contains("backreference"), "{e}");
    // Unterminated.
    let e = err("o:/abc");
    assert_eq!((e.offset, e.len), (2, 4), "{e}");
    assert!(e.message.contains("unterminated"), "{e}");
    // Flags.
    assert_eq!(span("o:/tap/gi"), (7, 2));
    // Empty.
    assert_eq!(span("o://").0, 2);
    // Keys without regex support.
    let e = err("a:/avon/");
    assert_eq!((e.offset, e.len), (2, 6), "{e}");
    assert!(e.message.contains("regular expression"), "{e}");
    assert_eq!(span("c:/r/").0, 2);
    // Unknown key wins.
    assert_eq!(span("foo:/x/"), (0, 3));
    // Comparison.
    assert_eq!(span("o>/x/"), (1, 1));
}

#[test]
fn colors() {
    use ColorField::{Colors, Identity};
    let mask = |field, op, m| color(field, op, ColorValue::Mask(m));
    assert_eq!(p("c:rg"), mask(Colors, Op::Colon, R | G));
    assert_eq!(
        p("color>=uw -c:red"),
        and(vec![
            mask(Colors, Op::Ge, W | U),
            not(mask(Colors, Op::Colon, R))
        ])
    );
    assert_eq!(p("id:c"), mask(Identity, Op::Colon, 0));
    assert_eq!(p("c:colorless"), mask(Colors, Op::Colon, 0));
    assert_eq!(p("c=2"), color(Colors, Op::Eq, ColorValue::Count(2)));
    assert_eq!(p("id<=1"), color(Identity, Op::Le, ColorValue::Count(1)));
    assert_eq!(
        p("c:multicolor"),
        color(Colors, Op::Colon, ColorValue::Multicolor)
    );
    for (name, m) in [
        ("white", W),
        ("blue", U),
        ("black", B),
        ("red", R),
        ("green", G),
        ("azorius", W | U),
        ("dimir", U | B),
        ("rakdos", B | R),
        ("gruul", R | G),
        ("selesnya", G | W),
        ("orzhov", W | B),
        ("izzet", U | R),
        ("golgari", B | G),
        ("boros", R | W),
        ("simic", G | U),
        ("bant", G | W | U),
        ("esper", W | U | B),
        ("grixis", U | B | R),
        ("jund", B | R | G),
        ("naya", R | G | W),
        ("abzan", W | B | G),
        ("jeskai", U | R | W),
        ("sultai", B | G | U),
        ("mardu", R | W | B),
        ("temur", G | U | R),
        ("silverquill", W | B),
        ("prismari", U | R),
        ("witherbloom", B | G),
        ("lorehold", R | W),
        ("quandrix", G | U),
        ("chaos", U | B | R | G),
        ("aggression", B | R | G | W),
        ("altruism", R | G | W | U),
        ("growth", G | W | U | B),
        ("artifice", W | U | B | R),
        ("wubrg", col::ALL),
    ] {
        assert_eq!(
            p(&format!("c:{name}")),
            mask(Colors, Op::Colon, m),
            "{name}"
        );
    }
    assert_eq!(span("c:wx"), (2, 2));
    assert_eq!(span("c<m"), (1, 1));
}

#[test]
fn mana() {
    assert_eq!(
        one("mana:{G}{U}"),
        Filter::Mana {
            op: Op::Colon,
            cost: cost("GU")
        }
    );
    assert_eq!(
        one("m:2WW"),
        Filter::Mana {
            op: Op::Colon,
            cost: cost("{2}{W}{W}")
        }
    );
    assert_eq!(
        one("m>3WU"),
        Filter::Mana {
            op: Op::Gt,
            cost: cost("3WU")
        }
    );
    assert_eq!(
        one("m:{R/P}"),
        Filter::Mana {
            op: Op::Colon,
            cost: cost("{R/P}")
        }
    );
    for op in ["=", "!=", "<", "<=", ">="] {
        assert!(parse(&format!("m{op}{{2/G}}")).is_ok(), "{op}");
    }
    let e = err("t:elf m:{Q}");
    assert_eq!((e.offset, e.len), (8, 3), "{e}");
    assert_eq!(span("m:W/U"), (2, 3));
    assert_eq!(
        one("devotion:{u/b}{u/b}{u/b}"),
        Filter::Devotion {
            op: Op::Colon,
            cost: cost("{U/B}{U/B}{U/B}")
        }
    );
    assert_eq!(
        one("devotion>=rr"),
        Filter::Devotion {
            op: Op::Ge,
            cost: cost("RR")
        }
    );
    assert_eq!(span("devotion:2r"), (9, 2));
    assert_eq!(span("devotion:{2/r}"), (9, 5));
    assert_eq!(one("is:hybrid"), Filter::Is(IsFlag::Hybrid));
    assert_eq!(one("is:phyrexian"), Filter::Is(IsFlag::Phyrexian));
}

#[test]
fn produces() {
    let prod = |op, m| {
        f(Filter::Produces {
            op,
            value: ColorValue::Mask(m),
        })
    };
    assert_eq!(p("produces=wu"), prod(Op::Eq, W | U));
    assert_eq!(p("produces:c"), prod(Op::Colon, col::C));
    assert_eq!(p("produces:gc"), prod(Op::Colon, G | col::C));
    assert_eq!(p("produces:colorless"), prod(Op::Colon, col::C));
    assert_eq!(p("produces>=izzet"), prod(Op::Ge, U | R));
    assert_eq!(span("produces:x"), (9, 1));
    assert_eq!(span("produces:2"), (9, 1));
}

#[test]
fn numbers() {
    assert_eq!(p("pow>=8"), num(NumField::Power, Op::Ge, 8.0));
    assert_eq!(
        p("c:u mv=5").to_owned(),
        and(vec![
            color(ColorField::Colors, Op::Colon, ColorValue::Mask(U)),
            num(NumField::Cmc, Op::Eq, 5.0)
        ])
    );
    for (key, field) in [
        ("pt", NumField::PowTou),
        ("powtou", NumField::PowTou),
        ("usd", NumField::Usd),
        ("eur", NumField::Eur),
        ("tix", NumField::Tix),
        ("edhrec", NumField::EdhrecRank),
        ("artists", NumField::Artists),
        ("illustrations", NumField::Illustrations),
        ("prints", NumField::Prints),
        ("paperprints", NumField::PaperPrints),
        ("sets", NumField::Sets),
        ("papersets", NumField::PaperSets),
    ] {
        assert_eq!(p(&format!("{key}>1")), num(field, Op::Gt, 1.0), "{key}");
    }
    assert_eq!(p("tix>15.00"), num(NumField::Tix, Op::Gt, 15.0));
    assert_eq!(
        one("pow>tou"),
        Filter::CompareFields {
            left: NumField::Power,
            op: Op::Gt,
            right: NumField::Toughness
        }
    );
    assert_eq!(
        one("toughness<=power"),
        Filter::CompareFields {
            left: NumField::Toughness,
            op: Op::Le,
            right: NumField::Power
        }
    );
    assert_eq!(
        one("mv=loy"),
        Filter::CompareFields {
            left: NumField::Cmc,
            op: Op::Eq,
            right: NumField::Loyalty
        }
    );
    assert_eq!(one("mv:even"), Filter::ManaValueEven(true));
    assert_eq!(one("manavalue:odd"), Filter::ManaValueEven(false));
    assert_eq!(one("cmc=EVEN"), Filter::ManaValueEven(true));
    assert_eq!(p("mv!=odd"), not(f(Filter::ManaValueEven(false))));
    assert_eq!(span("mv>even"), (2, 1));
    assert_eq!(span("pow:even"), (4, 4));
    assert_eq!(span("pow>banana"), (4, 6));
    // Prices and counts compare only with numbers.
    assert_eq!(span("usd>eur"), (4, 3));
    assert_eq!(span("pow>usd"), (4, 3));
}

#[test]
fn multi_faced_and_card_kinds() {
    for (v, flag) in [
        ("split", IsFlag::Split),
        ("flip", IsFlag::Flip),
        ("transform", IsFlag::Transform),
        ("tdfc", IsFlag::Transform),
        ("meld", IsFlag::Meld),
        ("meldpart", IsFlag::MeldPart),
        ("meldresult", IsFlag::MeldResult),
        ("leveler", IsFlag::Leveler),
        ("dfc", IsFlag::Dfc),
        ("mdfc", IsFlag::Mdfc),
        ("adventure", IsFlag::Adventure),
        ("spell", IsFlag::Spell),
        ("permanent", IsFlag::Permanent),
        ("historic", IsFlag::Historic),
        ("party", IsFlag::Party),
        ("outlaw", IsFlag::Outlaw),
        ("modal", IsFlag::Modal),
        ("vanilla", IsFlag::Vanilla),
        ("frenchvanilla", IsFlag::FrenchVanilla),
        ("bear", IsFlag::Bear),
        ("manland", IsFlag::Manland),
        ("creatureland", IsFlag::Manland),
        ("funny", IsFlag::Funny),
        ("commander", IsFlag::Commander),
        ("brawler", IsFlag::Brawler),
        ("companion", IsFlag::Companion),
        ("duelcommander", IsFlag::DuelCommander),
        ("oathbreaker", IsFlag::Oathbreaker),
        ("partner", IsFlag::Partner),
        ("gamechanger", IsFlag::GameChanger),
        ("reserved", IsFlag::Reserved),
        ("full", IsFlag::FullArt),
        ("fullart", IsFlag::FullArt),
        ("foil", IsFlag::Foil),
        ("nonfoil", IsFlag::NonFoil),
        ("etched", IsFlag::Etched),
        ("glossy", IsFlag::Glossy),
        ("hires", IsFlag::Hires),
        ("universesbeyond", IsFlag::UniversesBeyond),
        ("ub", IsFlag::UniversesBeyond),
        ("default", IsFlag::Default),
        ("atypical", IsFlag::Atypical),
        ("new", IsFlag::NewFrame),
        ("old", IsFlag::OldFrame),
        ("masterpiece", IsFlag::Masterpiece),
        ("digital", IsFlag::Digital),
        ("alchemy", IsFlag::Alchemy),
        ("promo", IsFlag::Promo),
        ("spotlight", IsFlag::Spotlight),
        ("scryfallpreview", IsFlag::ScryfallPreview),
        ("booster", IsFlag::Booster),
        ("reprint", IsFlag::Reprint),
        ("unique", IsFlag::Unique),
    ] {
        assert_eq!(one(&format!("is:{v}")), Filter::Is(flag.clone()), "{v}");
        assert_eq!(p(&format!("not:{v}")), not(is(flag)), "{v}");
    }
    assert_eq!(p("-not:reprint"), not(not(is(IsFlag::Reprint))));
}

#[test]
fn lands() {
    use LandCycle as L;
    for (v, cycle) in [
        ("bikeland", L::Bikeland),
        ("cycleland", L::Bikeland),
        ("bicycleland", L::Bikeland),
        ("bondland", L::Bondland),
        ("crowdland", L::Bondland),
        ("bbdland", L::Bondland),
        ("battlebondland", L::Bondland),
        ("bounceland", L::Bounceland),
        ("karoo", L::Bounceland),
        ("canopyland", L::Canopyland),
        ("canland", L::Canopyland),
        ("checkland", L::Checkland),
        ("dual", L::Dual),
        ("fastland", L::Fastland),
        ("fetchland", L::Fetchland),
        ("filterland", L::Filterland),
        ("gainland", L::Gainland),
        ("painland", L::Painland),
        ("pathway", L::Pathway),
        ("scryland", L::Scryland),
        ("surveilland", L::Surveilland),
        ("shadowland", L::Shadowland),
        ("snarl", L::Shadowland),
        ("shockland", L::Shockland),
        ("slowland", L::Slowland),
        ("storageland", L::Storageland),
        ("tangoland", L::Tangoland),
        ("battleland", L::Tangoland),
        ("tricycleland", L::Triome),
        ("trikeland", L::Triome),
        ("triome", L::Triome),
        ("triland", L::Triland),
    ] {
        assert_eq!(
            one(&format!("is:{v}")),
            Filter::Is(IsFlag::Land(cycle)),
            "{v}"
        );
    }
}

#[test]
fn promo_types_and_frame_effects() {
    let promo = |s: &str| Filter::Is(IsFlag::PromoType(s.into()));
    let effect = |s: &str| Filter::Is(IsFlag::FrameEffect(s.into()));
    for (q, want) in [
        ("is:judge_gift", "judgegift"),
        ("is:planeswalker_deck", "planeswalkerdeck"),
        ("is:datestamped", "datestamped"),
        ("is:prerelease", "prerelease"),
        ("is:league", "league"),
        ("is:buyabox", "buyabox"),
        ("is:giftbox", "giftbox"),
        ("is:intro_pack", "intropack"),
        ("is:gameday", "gameday"),
        ("is:release", "release"),
        ("is:fnm", "fnm"),
        ("is:arena_league", "arenaleague"),
        ("is:player_rewards", "playerrewards"),
        ("is:media_insert", "mediainsert"),
        ("is:instore", "instore"),
        ("is:convention", "convention"),
        ("is:set_promo", "setpromo"),
        ("is:serialized", "serialized"),
        ("is:surgefoil", "surgefoil"),
        ("IS:Box-Topper", "boxtopper"),
    ] {
        assert_eq!(one(q), promo(want), "{q}");
    }
    for (q, want) in [
        ("is:colorshifted", "colorshifted"),
        ("is:showcase", "showcase"),
        ("is:extendedart", "extendedart"),
        ("is:extended_art", "extendedart"),
        ("is:tombstone", "tombstone"),
        ("is:inverted", "inverted"),
    ] {
        assert_eq!(one(q), effect(want), "{q}");
    }
    // Named flags win over the lookups.
    assert_eq!(one("is:etched"), Filter::Is(IsFlag::Etched));
    assert_eq!(one("is:fullart"), Filter::Is(IsFlag::FullArt));
    assert_eq!(one("is:glossy"), Filter::Is(IsFlag::Glossy));
    assert_eq!(one("is:companion"), Filter::Is(IsFlag::Companion));
}

#[test]
fn rarity_sets_and_in() {
    assert_eq!(
        p("rarity:common e:ima new:rarity"),
        and(vec![
            f(Filter::Rarity {
                op: Op::Colon,
                value: Rarity::Common
            }),
            set("ima"),
            f(Filter::New(NewField::Rarity)),
        ])
    );
    for (v, field) in [
        ("rarity", NewField::Rarity),
        ("art", NewField::Art),
        ("artist", NewField::Artist),
        ("flavor", NewField::Flavor),
        ("frame", NewField::Frame),
        ("language", NewField::Language),
    ] {
        assert_eq!(one(&format!("new:{v}")), Filter::New(field), "{v}");
    }
    assert_eq!(span("new:color"), (4, 5));
    assert_eq!(one("b:WWK"), Filter::Block("wwk".into()));
    assert_eq!(one("g:fic"), Filter::Group("fic".into()));
    assert_eq!(span("s:\"war of\""), (2, 8));

    let in_ = |q: &str| match one(q) {
        Filter::In(v) => v,
        f => panic!("{q}: {f:?}"),
    };
    assert_eq!(in_("in:rare"), InValue::Rarity(Rarity::Rare));
    assert_eq!(in_("in:mythic"), InValue::Rarity(Rarity::Mythic));
    assert_eq!(in_("in:lea"), InValue::Set("lea".into()));
    assert_eq!(in_("in:M15"), InValue::Set("m15".into()));
    assert_eq!(in_("in:c"), InValue::Set("c".into()));
    assert_eq!(in_("in:paper"), InValue::Game(Game::Paper));
    assert_eq!(in_("in:mtgo"), InValue::Game(Game::Mtgo));
    assert_eq!(in_("in:arena"), InValue::Game(Game::Arena));
    assert_eq!(in_("in:ru"), InValue::Lang("ru".into()));
    assert_eq!(in_("in:zhs"), InValue::Lang("zhs".into()));
    assert_eq!(in_("in:japanese"), InValue::Lang("ja".into()));
    assert_eq!(in_("in:core"), InValue::SetType("core".into()));
    assert_eq!(
        in_("in:draftinnovation"),
        InValue::SetType("draft_innovation".into())
    );
    assert_eq!(
        in_("in:from_the_vault"),
        InValue::SetType("from_the_vault".into())
    );
    assert_eq!(in_("in:booster"), InValue::Booster);
    assert_eq!(span("in:a.b"), (3, 3));
    assert_eq!(span("in>lea"), (2, 1));
}

#[test]
fn set_types() {
    for t in [
        "core",
        "expansion",
        "masters",
        "alchemy",
        "masterpiece",
        "arsenal",
        "from_the_vault",
        "spellbook",
        "premium_deck",
        "duel_deck",
        "draft_innovation",
        "treasure_chest",
        "commander",
        "planechase",
        "archenemy",
        "vanguard",
        "funny",
        "starter",
        "box",
        "promo",
        "token",
        "memorabilia",
        "minigame",
        "eternal",
    ] {
        assert_eq!(one(&format!("st:{t}")), Filter::SetType(t.into()), "{t}");
        let squashed = t.replace('_', "");
        assert_eq!(
            one(&format!("st:{squashed}")),
            Filter::SetType(t.into()),
            "{t}"
        );
    }
    let e = err("st:bogus");
    assert_eq!((e.offset, e.len), (3, 5), "{e}");
    assert!(e.message.contains("draft_innovation"), "{e}");
}

#[test]
fn languages() {
    let lang = |q: &str| match one(q) {
        Filter::Lang(LangValue::Code(c)) => c,
        f => panic!("{q}: {f:?}"),
    };
    for (v, code) in [
        ("en", "en"),
        ("english", "en"),
        ("spanish", "es"),
        ("french", "fr"),
        ("german", "de"),
        ("italian", "it"),
        ("portuguese", "pt"),
        ("japanese", "ja"),
        ("jp", "ja"),
        ("Korean", "ko"),
        ("russian", "ru"),
        ("zhs", "zhs"),
        ("zht", "zht"),
        ("\"chinese simplified\"", "zhs"),
        ("simplified_chinese", "zhs"),
        ("\"Chinese Traditional\"", "zht"),
        ("traditionalchinese", "zht"),
        ("hebrew", "he"),
        ("latin", "la"),
        ("\"ancient greek\"", "grc"),
        ("arabic", "ar"),
        ("sanskrit", "sa"),
        ("phyrexian", "ph"),
        ("quenya", "qya"),
        ("QYA", "qya"),
    ] {
        assert_eq!(lang(&format!("lang:{v}")), code, "{v}");
    }
    assert_eq!(one("lang:any"), Filter::Lang(LangValue::Any));
    assert_eq!(span("lang:klingon"), (5, 7));
}

#[test]
fn printing_keys() {
    assert_eq!(one("border:White"), Filter::Border("white".into()));
    assert_eq!(
        one("border:borderless"),
        Filter::Border("borderless".into())
    );
    let e = err("border>black");
    assert_eq!((e.offset, e.len), (6, 1), "{e}");
    assert_eq!(span("border:pink"), (7, 4));
    for ed in ["1993", "1997", "2003", "2015", "future"] {
        assert_eq!(
            one(&format!("frame:{ed}")),
            Filter::Frame(FrameValue::Edition(ed.into()))
        );
    }
    for fx in [
        "legendary",
        "colorshifted",
        "tombstone",
        "enchantment",
        "showcase",
    ] {
        assert_eq!(
            one(&format!("frame:{fx}")),
            Filter::Frame(FrameValue::Effect(fx.into()))
        );
    }
    assert_eq!(span("frame:2010"), (6, 4));
    for s in ["oval", "acorn", "triangle", "arena"] {
        assert_eq!(one(&format!("stamp:{s}")), Filter::Stamp(s.into()));
    }
    assert_eq!(span("stamp:star"), (6, 4));
    assert_eq!(one("game:arena"), Filter::Game(Game::Arena));
    assert_eq!(one("game:Paper"), Filter::Game(Game::Paper));
    assert_eq!(one("game:mtgo"), Filter::Game(Game::Mtgo));
    assert_eq!(span("game:xbox"), (5, 4));
}

#[test]
fn dates() {
    let date = |op, value| f(Filter::Date { op, value });
    assert_eq!(
        p("date>=2015-08-18"),
        date(Op::Ge, DateValue::Date("2015-08-18".into()))
    );
    assert_eq!(p("date>ORI"), date(Op::Gt, DateValue::Set("ori".into())));
    assert_eq!(p("date>now"), date(Op::Gt, DateValue::Today));
    assert_eq!(p("date<=today"), date(Op::Le, DateValue::Today));
    assert_eq!(span("date:2015-13-01"), (5, 10));
    assert_eq!(span("date:2015"), (5, 4));
    assert_eq!(span("date:2015/08/18"), (5, 10));
    assert_eq!(
        p("year=2026"),
        f(Filter::Year {
            op: Op::Eq,
            value: 2026
        })
    );
}

#[test]
fn display_options() {
    use QueryOption as Q;
    for (q, o) in [
        ("unique:cards", Q::Unique(Unique::Cards)),
        ("unique:prints", Q::Unique(Unique::Prints)),
        ("unique:art", Q::Unique(Unique::Art)),
        ("++", Q::Unique(Unique::Prints)),
        ("@@", Q::Unique(Unique::Art)),
        ("display:grid", Q::Display(DisplayMode::Grid)),
        ("display:checklist", Q::Display(DisplayMode::Checklist)),
        ("display:full", Q::Display(DisplayMode::Full)),
        ("display:text", Q::Display(DisplayMode::Text)),
        ("direction:asc", Q::Direction(Direction::Asc)),
        ("direction:desc", Q::Direction(Direction::Desc)),
        ("cheapest:usd", Q::Cheapest(Currency::Usd)),
        ("cheapest:eur", Q::Cheapest(Currency::Eur)),
        ("cheapest:tix", Q::Cheapest(Currency::Tix)),
        ("prefer:oldest", Q::Prefer(Prefer::Oldest)),
        ("prefer:newest", Q::Prefer(Prefer::Newest)),
        ("prefer:usd-low", Q::Prefer(Prefer::PriceLow(Currency::Usd))),
        (
            "prefer:usd-high",
            Q::Prefer(Prefer::PriceHigh(Currency::Usd)),
        ),
        ("prefer:eur-low", Q::Prefer(Prefer::PriceLow(Currency::Eur))),
        (
            "prefer:eur-high",
            Q::Prefer(Prefer::PriceHigh(Currency::Eur)),
        ),
        ("prefer:tix-low", Q::Prefer(Prefer::PriceLow(Currency::Tix))),
        (
            "prefer:tix-high",
            Q::Prefer(Prefer::PriceHigh(Currency::Tix)),
        ),
        ("prefer:promo", Q::Prefer(Prefer::Promo)),
        ("prefer:default", Q::Prefer(Prefer::Default)),
        ("prefer:atypical", Q::Prefer(Prefer::Atypical)),
        ("prefer:universesbeyond", Q::Prefer(Prefer::UniversesBeyond)),
        ("prefer:ub", Q::Prefer(Prefer::UniversesBeyond)),
        (
            "prefer:notuniversesbeyond",
            Q::Prefer(Prefer::NotUniversesBeyond),
        ),
        ("prefer:notub", Q::Prefer(Prefer::NotUniversesBeyond)),
    ] {
        assert_eq!(p(q), opt(o), "{q}");
    }
    use OrderKey as O;
    for (v, k) in [
        ("artist", O::Artist),
        ("cmc", O::Cmc),
        ("power", O::Power),
        ("toughness", O::Toughness),
        ("set", O::Set),
        ("name", O::Name),
        ("usd", O::Usd),
        ("tix", O::Tix),
        ("eur", O::Eur),
        ("rarity", O::Rarity),
        ("color", O::Color),
        ("released", O::Released),
        ("spoiled", O::Spoiled),
        ("edhrec", O::Edhrec),
        ("penny", O::Penny),
        ("review", O::Review),
        ("imageupdated", O::ImageUpdated),
    ] {
        assert_eq!(p(&format!("order:{v}")), opt(Q::Order(k)), "{v}");
    }
    let e = err("t:elf order:foo");
    assert_eq!((e.offset, e.len), (12, 3), "{e}");
    assert!(e.message.contains("imageupdated"), "{e}");
    assert_eq!(span("unique>art"), (6, 1));
    assert_eq!(span("prefer:usd-medium"), (7, 10));
    assert_eq!(span("display:grid2"), (8, 5));
    assert_eq!(span("cheapest:gold"), (9, 4));
    assert_eq!(span("direction:up"), (10, 2));
}

#[test]
fn offline_unsupported_keys() {
    for (q, key_len) in [
        ("art:squirrel", 3),
        ("atag:squirrel", 4),
        ("arttag:squirrel", 6),
        ("function:removal", 8),
        ("otag:removal", 4),
        ("oracletag:removal", 9),
        ("cube:vintage", 4),
    ] {
        let e = err(q);
        assert_eq!((e.offset, e.len), (0, key_len), "{q}: {e}");
        assert!(e.message.contains("offline"), "{q}: {e}");
    }
    let e = err("t:planeswalker cube:modern");
    assert_eq!((e.offset, e.len), (15, 4), "{e}");
}

/// Every example query on Scryfall's syntax page.
#[test]
fn syntax_page_examples() {
    use ColorField::{Colors, Identity};
    use QueryOption as Q;
    let t = |v: &str| text(TextField::Type, v);
    let o = |v: &str| text(TextField::Oracle, v);
    let a = |v: &str| text(TextField::Artist, v);
    let mask = |field, op, m| color(field, op, ColorValue::Mask(m));
    let rarity = |op, value| f(Filter::Rarity { op, value });
    let in_ = |v| f(Filter::In(v));
    let year = |op, value| f(Filter::Year { op, value });
    let date = |op, value| f(Filter::Date { op, value });
    let promo = |s: &str| is(IsFlag::PromoType(s.into()));
    let examples: Vec<(&str, Expr)> = vec![
        ("c:rg", mask(Colors, Op::Colon, R | G)),
        (
            "color>=uw -c:red",
            and(vec![
                mask(Colors, Op::Ge, W | U),
                not(mask(Colors, Op::Colon, R)),
            ]),
        ),
        (
            "id<=esper t:instant",
            and(vec![mask(Identity, Op::Le, W | U | B), t("instant")]),
        ),
        (
            "id:c t:land",
            and(vec![mask(Identity, Op::Colon, 0), t("land")]),
        ),
        (
            "c=2 is:bear",
            and(vec![
                color(Colors, Op::Eq, ColorValue::Count(2)),
                is(IsFlag::Bear),
            ]),
        ),
        ("t:merfolk t:legend", and(vec![t("merfolk"), t("legend")])),
        (
            "t:goblin -t:creature",
            and(vec![t("goblin"), not(t("creature"))]),
        ),
        ("o:draw t:creature", and(vec![o("draw"), t("creature")])),
        (r#"o:"~ enters tapped""#, o("~ enters tapped")),
        (
            "kw:flying -t:creature",
            and(vec![
                f(Filter::Keyword("flying".into())),
                not(t("creature")),
            ]),
        ),
        (
            "mana:{G}{U}",
            f(Filter::Mana {
                op: Op::Colon,
                cost: cost("{G}{U}"),
            }),
        ),
        (
            "m:2WW",
            f(Filter::Mana {
                op: Op::Colon,
                cost: cost("2WW"),
            }),
        ),
        (
            "m>3WU",
            f(Filter::Mana {
                op: Op::Gt,
                cost: cost("3WU"),
            }),
        ),
        (
            "m:{R/P}",
            f(Filter::Mana {
                op: Op::Colon,
                cost: cost("{R/P}"),
            }),
        ),
        (
            "c:u mv=5",
            and(vec![
                mask(Colors, Op::Colon, U),
                num(NumField::Cmc, Op::Eq, 5.0),
            ]),
        ),
        (
            "devotion:{u/b}{u/b}{u/b}",
            f(Filter::Devotion {
                op: Op::Colon,
                cost: cost("{u/b}{u/b}{u/b}"),
            }),
        ),
        (
            "produces=wu",
            f(Filter::Produces {
                op: Op::Eq,
                value: ColorValue::Mask(W | U),
            }),
        ),
        ("pow>=8", num(NumField::Power, Op::Ge, 8.0)),
        (
            "pow>tou c:w t:creature",
            and(vec![
                f(Filter::CompareFields {
                    left: NumField::Power,
                    op: Op::Gt,
                    right: NumField::Toughness,
                }),
                mask(Colors, Op::Colon, W),
                t("creature"),
            ]),
        ),
        (
            "t:planeswalker loy=3",
            and(vec![t("planeswalker"), num(NumField::Loyalty, Op::Eq, 3.0)]),
        ),
        ("is:meld", is(IsFlag::Meld)),
        ("is:split", is(IsFlag::Split)),
        (
            "c>=br is:spell f:duel",
            and(vec![
                mask(Colors, Op::Ge, B | R),
                is(IsFlag::Spell),
                fmt(Legality::Legal, "duel"),
            ]),
        ),
        (
            "is:permanent t:rebel",
            and(vec![is(IsFlag::Permanent), t("rebel")]),
        ),
        ("is:vanilla", is(IsFlag::Vanilla)),
        ("t:vanguard", t("vanguard")),
        (
            "t:plane -t:planeswalker",
            and(vec![t("plane"), not(t("planeswalker"))]),
        ),
        ("t:scheme", t("scheme")),
        ("t:phenomenon", t("phenomenon")),
        ("st:memorabilia", f(Filter::SetType("memorabilia".into()))),
        ("is:funny", is(IsFlag::Funny)),
        (
            "power include:extras",
            and(vec![name("power"), f(Filter::IncludeExtras)]),
        ),
        (
            "r:common t:artifact",
            and(vec![rarity(Op::Colon, Rarity::Common), t("artifact")]),
        ),
        ("r>=r", rarity(Op::Ge, Rarity::Rare)),
        (
            "rarity:common e:ima new:rarity",
            and(vec![
                rarity(Op::Colon, Rarity::Common),
                set("ima"),
                f(Filter::New(NewField::Rarity)),
            ]),
        ),
        (
            "in:rare -rarity:rare",
            and(vec![
                in_(InValue::Rarity(Rarity::Rare)),
                not(rarity(Op::Colon, Rarity::Rare)),
            ]),
        ),
        ("e:war", set("war")),
        (
            "e:war is:booster",
            and(vec![set("war"), is(IsFlag::Booster)]),
        ),
        ("b:wwk", f(Filter::Block("wwk".into()))),
        (
            "g:fin or g:fic",
            Expr::Or(vec![
                f(Filter::Group("fin".into())),
                f(Filter::Group("fic".into())),
            ]),
        ),
        (
            "in:lea in:m15",
            and(vec![
                in_(InValue::Set("lea".into())),
                in_(InValue::Set("m15".into())),
            ]),
        ),
        (
            "is:datestamped is:prerelease",
            and(vec![promo("datestamped"), promo("prerelease")]),
        ),
        (
            "c:g t:creature f:pauper",
            and(vec![
                mask(Colors, Op::Colon, G),
                t("creature"),
                fmt(Legality::Legal, "pauper"),
            ]),
        ),
        ("banned:legacy", fmt(Legality::Banned, "legacy")),
        ("is:commander", is(IsFlag::Commander)),
        ("is:reserved", is(IsFlag::Reserved)),
        (
            "edhrecrank<=100 sort:edhrec",
            and(vec![
                num(NumField::EdhrecRank, Op::Le, 100.0),
                opt(Q::Order(OrderKey::Edhrec)),
            ]),
        ),
        (r#"a:"proce""#, a("proce")),
        ("ft:mishra", text(TextField::Flavor, "mishra")),
        (
            "ft:designed e:m15",
            and(vec![text(TextField::Flavor, "designed"), set("m15")]),
        ),
        ("wm:orzhov", f(Filter::Watermark("orzhov".into()))),
        (
            "e:m10 new:art is:reprint",
            and(vec![
                set("m10"),
                f(Filter::New(NewField::Art)),
                is(IsFlag::Reprint),
            ]),
        ),
        (
            "new:art -new:artist st:masters game:paper",
            and(vec![
                f(Filter::New(NewField::Art)),
                not(f(Filter::New(NewField::Artist))),
                f(Filter::SetType("masters".into())),
                f(Filter::Game(Game::Paper)),
            ]),
        ),
        (
            "new:flavor e:m15 is:reprint",
            and(vec![
                f(Filter::New(NewField::Flavor)),
                set("m15"),
                is(IsFlag::Reprint),
            ]),
        ),
        (
            "border:white t:creature",
            and(vec![f(Filter::Border("white".into())), t("creature")]),
        ),
        (
            "is:new r:mythic",
            and(vec![
                is(IsFlag::NewFrame),
                rarity(Op::Colon, Rarity::Mythic),
            ]),
        ),
        (
            "is:old t:artifact",
            and(vec![is(IsFlag::OldFrame), t("artifact")]),
        ),
        ("is:hires", is(IsFlag::Hires)),
        ("is:foil e:c16", and(vec![is(IsFlag::Foil), set("c16")])),
        (
            "frame:2003 new:frame in:fut is:reprint",
            and(vec![
                f(Filter::Frame(FrameValue::Edition("2003".into()))),
                f(Filter::New(NewField::Frame)),
                in_(InValue::Set("fut".into())),
                is(IsFlag::Reprint),
            ]),
        ),
        ("game:arena", f(Filter::Game(Game::Arena))),
        (
            "-in:mtgo f:legacy",
            and(vec![
                not(in_(InValue::Game(Game::Mtgo))),
                fmt(Legality::Legal, "legacy"),
            ]),
        ),
        ("is:promo", is(IsFlag::Promo)),
        ("is:spotlight", is(IsFlag::Spotlight)),
        ("year<=1994", year(Op::Le, 1994)),
        ("year=2026", year(Op::Eq, 2026)),
        (
            "date>=2015-08-18",
            date(Op::Ge, DateValue::Date("2015-08-18".into())),
        ),
        ("date>ori", date(Op::Gt, DateValue::Set("ori".into()))),
        ("date>now", date(Op::Gt, DateValue::Today)),
        (
            "e:c16 not:reprint",
            and(vec![set("c16"), not(is(IsFlag::Reprint))]),
        ),
        ("e:ktk is:unique", and(vec![set("ktk"), is(IsFlag::Unique)])),
        ("sets>=20", num(NumField::Sets, Op::Ge, 20.0)),
        (
            "e:arn papersets=1",
            and(vec![set("arn"), num(NumField::PaperSets, Op::Eq, 1.0)]),
        ),
        (
            "lang:japanese",
            f(Filter::Lang(LangValue::Code("ja".into()))),
        ),
        (
            "lang:any t:planeswalker unique:prints",
            and(vec![
                f(Filter::Lang(LangValue::Any)),
                t("planeswalker"),
                opt(Q::Unique(Unique::Prints)),
            ]),
        ),
        (
            "lang:ko new:language t:goblin",
            and(vec![
                f(Filter::Lang(LangValue::Code("ko".into()))),
                f(Filter::New(NewField::Language)),
                t("goblin"),
            ]),
        ),
        (
            "in:ru in:zhs",
            and(vec![
                in_(InValue::Lang("ru".into())),
                in_(InValue::Lang("zhs".into())),
            ]),
        ),
        ("is:dual", is(IsFlag::Land(LandCycle::Dual))),
        ("is:fetchland", is(IsFlag::Land(LandCycle::Fetchland))),
        (
            "is:colorshifted",
            is(IsFlag::FrameEffect("colorshifted".into())),
        ),
        (
            "-fire c:r t:instant",
            and(vec![
                not(name("fire")),
                mask(Colors, Op::Colon, R),
                t("instant"),
            ]),
        ),
        (
            "o:changeling -t:creature",
            and(vec![o("changeling"), not(t("creature"))]),
        ),
        (
            "not:reprint e:c16",
            and(vec![not(is(IsFlag::Reprint)), set("c16")]),
        ),
        (
            "t:creature o:/^{T}:/",
            and(vec![t("creature"), regex(RegexField::Oracle, "^{T}:")]),
        ),
        (
            r"t:instant o:/\spp/",
            and(vec![t("instant"), regex(RegexField::Oracle, r"\spp")]),
        ),
        (r"name:/\bizzet\b/", regex(RegexField::Name, r"\bizzet\b")),
        ("!fire", f(Filter::ExactName("fire".into()))),
        (
            r#"!"sift through sands""#,
            f(Filter::ExactName("siftthroughsands".into())),
        ),
        ("t:fish or t:bird", Expr::Or(vec![t("fish"), t("bird")])),
        (
            "t:land (a:titus or a:avon)",
            and(vec![t("land"), Expr::Or(vec![a("titus"), a("avon")])]),
        ),
        (
            "t:legendary (t:goblin or t:elf)",
            and(vec![t("legendary"), Expr::Or(vec![t("goblin"), t("elf")])]),
        ),
        (
            "through (depths or sands or mists)",
            and(vec![
                name("through"),
                Expr::Or(vec![name("depths"), name("sands"), name("mists")]),
            ]),
        ),
        (
            r#"!"Lightning Bolt" unique:prints"#,
            and(vec![
                f(Filter::ExactName("lightningbolt".into())),
                opt(Q::Unique(Unique::Prints)),
            ]),
        ),
        (
            "t:forest a:avon unique:art",
            and(vec![t("forest"), a("avon"), opt(Q::Unique(Unique::Art))]),
        ),
        (
            "f:modern order:rarity direction:asc",
            and(vec![
                fmt(Legality::Legal, "modern"),
                opt(Q::Order(OrderKey::Rarity)),
                opt(Q::Direction(Direction::Asc)),
            ]),
        ),
        (
            "t:human display:text",
            and(vec![t("human"), opt(Q::Display(DisplayMode::Text))]),
        ),
        (
            "in:leb game:paper prefer:newest",
            and(vec![
                in_(InValue::Set("leb".into())),
                f(Filter::Game(Game::Paper)),
                opt(Q::Prefer(Prefer::Newest)),
            ]),
        ),
        (
            "year=2025 prefer:atypical",
            and(vec![year(Op::Eq, 2025), opt(Q::Prefer(Prefer::Atypical))]),
        ),
        // Regex help page examples.
        (
            r"oracle:/artifact (\w* )?token/",
            regex(RegexField::Oracle, r"artifact (\w* )?token"),
        ),
        (
            r"name:/^\w+ling$/ t:shapeshifter",
            and(vec![
                regex(RegexField::Name, r"^\w+ling$"),
                t("shapeshifter"),
            ]),
        ),
    ];
    for (q, want) in examples {
        assert_eq!(p(q), want, "{q}");
    }
    // Examples that need data that isn't in Scryfall's bulk files.
    for q in [
        "cube:vintage",
        "cube:modern t:planeswalker",
        "art:squirrel",
        "function:removal",
    ] {
        assert!(parse(q).is_err(), "{q}");
    }
}

#[test]
fn operator_restrictions() {
    for q in [
        "is>foil",
        "not<foil",
        "name>bolt",
        "kw!=flying",
        "wm>orzhov",
        "has>watermark",
        "st>core",
        "new>art",
        "lang>en",
        "frame>2003",
        "stamp>oval",
        "game>paper",
        "include>extras",
        "order>name",
        "s>war",
        "b>wwk",
        "g>fin",
        "f>modern",
    ] {
        let e = err(q);
        let op_start = q.find(['>', '<', '!']).unwrap();
        assert_eq!(e.offset, op_start, "{q}: {e}");
    }
}

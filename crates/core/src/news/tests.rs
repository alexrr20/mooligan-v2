use std::sync::atomic::{AtomicU32, Ordering};

use super::parse::{feed, plain, timestamp};
use super::*;

const PLAIN: Source = Source {
    name: "Site",
    url: "https://site.test/feed",
    only: None,
    except: &[],
};

fn titles(stories: &[Story]) -> Vec<&str> {
    stories.iter().map(|s| s.title.as_str()).collect()
}

#[test]
fn reads_rss() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:atom="http://www.w3.org/2005/Atom"><channel>
  <title>Site</title>
  <atom:link href="https://site.test/feed" rel="self"/>
  <link>https://site.test</link>
  <item>
    <title>Magic&#8217;s <![CDATA[&#8220;best&#8221; <em>cards</em> &amp; more]]></title>
    <link>https://site.test/best</link>
    <pubDate>Mon, 21 Dec 2026 11:31:19 +0000</pubDate>
  </item>
  <item><title>No date</title><link>https://site.test/x</link></item>
  <item><title>Not the web</title><link>file:///etc/passwd</link>
    <pubDate>Mon, 21 Dec 2026 11:31:19 GMT</pubDate></item>
  <item><title> </title><link>https://site.test/blank</link>
    <pubDate>Mon, 21 Dec 2026 11:31:19 GMT</pubDate></item>
</channel></rss>"#;
    assert_eq!(
        feed(xml, &PLAIN).unwrap(),
        [Story {
            title: "Magic’s “best” cards & more".into(),
            url: "https://site.test/best".into(),
            source: "Site".into(),
            published_at: 1_797_852_679_000,
        }]
    );
}

#[test]
fn reads_atom() {
    let xml = r#"<feed xmlns="http://www.w3.org/2005/Atom">
  <link rel="self" href="https://site.test/feed"/>
  <entry>
    <published>2026-12-21T04:00:04Z</published>
    <updated>2026-12-21T13:30:10Z</updated>
    <link rel="edit" href="https://site.test/edit"/>
    <link rel="alternate" type="text/html" href="https://site.test/a"/>
    <title>3 &lt; 4: a tale</title>
  </entry>
</feed>"#;
    let stories = feed(xml, &PLAIN).unwrap();
    assert_eq!(titles(&stories), ["3 < 4: a tale"]);
    assert_eq!(stories[0].url, "https://site.test/a");
    assert_eq!(stories[0].published_at, 1_797_825_604_000);
}

#[test]
fn keeps_to_the_wanted_categories() {
    let item = |title: &str, categories: &[&str]| {
        let categories: String = categories
            .iter()
            .map(|c| format!("<category><![CDATA[{c}]]></category>"))
            .collect();
        format!(
            "<item><title>{title}</title><link>https://site.test/{title}</link>\
             <pubDate>Mon, 21 Dec 2026 11:31:19 GMT</pubDate>{categories}</item>"
        )
    };
    let xml = format!(
        "<rss><channel>{}{}{}</channel></rss>",
        item("magic", &["News", "Magic: The Gathering"]),
        item("riftbound", &["News", "Riftbound"]),
        item("ad", &["Magic: The Gathering", "Sale"]),
    );
    let source = Source {
        only: Some("Magic: The Gathering"),
        except: &["Sale"],
        ..PLAIN
    };
    assert_eq!(titles(&feed(&xml, &source).unwrap()), ["magic"]);
}

#[test]
fn refuses_what_is_not_a_feed() {
    assert!(matches!(
        feed("<html><body/></html>", &PLAIN),
        Err(Error::NoStories)
    ));
    assert!(matches!(feed("Just a moment…", &PLAIN), Err(Error::Xml(_))));
    let bomb = r#"<!DOCTYPE r [<!ENTITY a "aa">]><rss><item><title>&a;</title></item></rss>"#;
    assert!(matches!(feed(bomb, &PLAIN), Err(Error::Xml(_))));
}

#[test]
fn plain_text() {
    for (html, text) in [
        ("<b>Bold</b> &amp;  more", "Bold & more"),
        ("1 < 2 > 0", "1 < 2 > 0"),
        ("<amp;", "<amp;"),
        ("<b>a</b> <c &amp; d", "a <c & d"),
    ] {
        assert_eq!(plain(html), text);
    }
    // Takes minutes if each `<` looks through the rest.
    let open = "<a".repeat(2_000_000);
    assert_eq!(plain(&open), open);
}

#[test]
fn timestamps() {
    let noon = 1_797_854_400_000;
    for s in [
        "Mon, 21 Dec 2026 12:00:00 +0000",
        "Mon, 21 Dec 2026 12:00:00 Z",
        "21 Dec 2026 12:00 GMT",
        "Mon, 21 Dec 2026 07:00:00 -0500",
        "Mon, 21 Dec 2026 07:00:00 EST",
        "2026-12-21T12:00:00Z",
        "2026-12-21T13:30:00+01:30",
        "2026-12-21T12:00:00.000-00:00",
    ] {
        assert_eq!(timestamp(s), Some(noon), "{s}");
    }
    for s in [
        "",
        "yesterday",
        "2026-12-21",
        "2026-13-21T12:00:00Z",
        "2026-12-21T25:00:00Z",
        "2026-12-21T12:00:00",
        "Mon, 31 Feb 2026 12:00:00 +0000",
        "Mon, 21 Dec 2026 12:00:00 XYZ",
        "2026-12-21T12:00:xxZ",
        "2026-12-21T12:00:61Z",
        "2026-12-21T12:00:00:00Z",
        "2026-12-21T12:00:00+00:99",
        "2026-12-21T12:00:00+24:00",
        "2026-12-21T12:00:00+0a0:00",
    ] {
        assert_eq!(timestamp(s), None, "{s}");
    }
}

/// A feed with a story per title, the first an hour newer than the second…
fn rss(titles: &[&str]) -> String {
    let items: String = titles
        .iter()
        .enumerate()
        .map(|(i, title)| {
            format!(
                "<item><title>{title}</title><link>https://site.test/{i}</link>\
                 <pubDate>Mon, 21 Dec 2026 {:02}:00:00 GMT</pubDate></item>",
                20 - i
            )
        })
        .collect();
    format!("<rss><channel>{items}</channel></rss>")
}

fn cache_file() -> PathBuf {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    std::env::temp_dir()
        .join(format!(
            "scrollrack-news-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        ))
        .join("news.json")
}

#[test]
fn a_failing_source_keeps_its_stories() {
    let cache = cache_file();
    let first = Feed::with_fetch(cache.clone(), |s| match s.name {
        "MTGGoldfish" => Ok(rss(&["old a", "old b"])),
        "MTG Salvation" => Ok(rss(&["old c"])),
        _ => Err(Error::NoStories),
    });
    assert_eq!(first.cached(), None);
    let news = first.refresh().unwrap();
    assert_eq!(titles(&news.stories), ["old a", "old c", "old b"]);
    assert_eq!(first.cached(), Some(news));

    let second = Feed::with_fetch(cache.clone(), |s| match s.name {
        "MTGGoldfish" => Err(Error::NoStories),
        "MTG Salvation" => Ok(rss(&["new c"])),
        _ => Err(Error::NoStories),
    });
    let news = second.refresh().unwrap();
    assert_eq!(titles(&news.stories), ["old a", "new c", "old b"]);

    // Offline: an error, and the file stays as it was.
    let offline = Feed::with_fetch(cache.clone(), |_| Err(Error::NoStories));
    assert!(matches!(offline.refresh(), Err(Error::Unavailable(_))));
    assert_eq!(offline.cached(), Some(news));

    fs::write(&cache, "{").unwrap();
    assert_eq!(offline.cached(), None);
    fs::remove_dir_all(cache.parent().unwrap()).unwrap();
}

#[test]
fn latest_mixes_the_sources() {
    let story = |source: &str, published_at| Story {
        title: format!("{source}{published_at}"),
        url: "https://site.test".into(),
        source: source.into(),
        published_at,
    };
    let news = News {
        stories: vec![
            story("a", 9),
            story("a", 8),
            story("a", 7),
            story("b", 6),
            story("a", 5),
            story("c", 4),
        ],
        fetched_at: 0,
    };
    let latest = |limit, per_source| -> Vec<String> {
        let stories = news.latest(limit, per_source);
        stories.into_iter().map(|s| s.title.clone()).collect()
    };
    assert_eq!(latest(9, 2), ["a9", "a8", "b6", "c4"]);
    assert_eq!(latest(3, 2), ["a9", "a8", "b6"]);
}

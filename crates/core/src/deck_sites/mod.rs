//! Decks on deck building sites, by the link to their page: [`find`] reads the
//! link, [`fetch`] gets the deck as a card list for [`crate::decks`] to import.
//! [`popular`] looks for decks on Archidekt, for [`crate::buildable`].
//!
//! Only sites that let programs read their decks are asked, and only when
//! someone gives a link to one or asks to look for some: Archidekt, whose staff
//! call its API open for reading, and Scryfall. The others turn programs away (Moxfield, TappedOut
//! and Deckstats answer 403) or rule it out (MTGGoldfish's `robots.txt`), so
//! for those there's only [`Error::Closed`], saying what to do instead.

use std::time::Duration;

mod read;
#[cfg(test)]
mod tests;

const USER_AGENT: &str = "scrollrack/0.1";
/// Archidekt says a lot about every card: 100 of them take about 300 KB.
const MAX_BYTES: u64 = 32 << 20;

/// A site with decks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Site {
    Archidekt,
    Scryfall,
    /// Doesn't let programs read its decks; its name.
    Closed(&'static str),
}

/// Sites people have decks on that can't be read, by their domains.
const CLOSED: &[(&str, &str)] = &[
    ("moxfield.com", "Moxfield"),
    ("mtggoldfish.com", "MTGGoldfish"),
    ("tappedout.net", "TappedOut"),
    ("deckstats.net", "Deckstats"),
    ("aetherhub.com", "AetherHub"),
    ("manabox.app", "ManaBox"),
    ("deckbox.org", "Deckbox"),
    ("edhrec.com", "EDHREC"),
    ("mtgtop8.com", "MTGTop8"),
    ("melee.gg", "Melee"),
];

impl Site {
    pub fn name(self) -> &'static str {
        match self {
            Site::Archidekt => "Archidekt",
            Site::Scryfall => "Scryfall",
            Site::Closed(name) => name,
        }
    }
}

/// A link to a deck.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub site: Site,
    /// The deck's on the site. Nothing for a [`Site::Closed`] one.
    id: String,
}

/// A deck as its site has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteDeck {
    pub name: Option<String>,
    /// A key of [`crate::legality`]'s formats.
    pub format: Option<&'static str>,
    /// In [`crate::decklist`]'s Arena syntax, with the printings and finishes.
    pub text: String,
    /// People who like it, if the site says.
    pub likes: i64,
}

/// What a deck has to have, by the card's full name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Having {
    Card(String),
    Commander(String),
}

/// A public deck in the results of a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    /// Archidekt's.
    pub id: i64,
    pub name: String,
    /// The username of whoever made it.
    pub owner: String,
    pub views: i64,
    pub comments: i64,
    /// Cards in the deck, as Archidekt counts them.
    pub size: u32,
    /// Those of the costs in it, as [`crate::model::color`] has them.
    pub colors: u8,
    /// What its owner says it's about, such as "Elves" or "Budget".
    pub tags: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "{0} doesn't let apps read its decks. Export the deck there as text, and paste the list."
    )]
    Closed(&'static str),
    #[error("that isn't a link to a deck Scroll Rack can read. Archidekt's and Scryfall's work.")]
    Unknown,
    #[error("{0} has no such deck, or it's private")]
    NotFound(&'static str),
    #[error("{0} is getting too many requests; try again in a few minutes")]
    Busy(&'static str),
    #[error("can't reach {0}: {1}")]
    Http(&'static str, Box<ureq::Error>),
    #[error("{0} answered with something that isn't a deck")]
    Unreadable(&'static str),
    #[error("that deck has no cards")]
    Empty,
}

/// The link `text` consists of. `None` if it isn't one, but a card list, say;
/// [`Error::Unknown`] if it's a link to something else.
pub fn find(text: &str) -> Option<Result<Link, Error>> {
    let text = text.trim();
    let (scheme, rest) = match text.split_once("://") {
        Some((scheme, rest)) => (Some(scheme.to_ascii_lowercase()), rest),
        None => (None, text),
    };
    if text.contains(char::is_whitespace) || rest.is_empty() {
        return None;
    }
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.to_ascii_lowercase();
    let on = |domain: &str| {
        (host.strip_suffix(domain)).is_some_and(|sub| sub.is_empty() || sub.ends_with('.'))
    };
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let web = matches!(scheme.as_deref(), Some("http" | "https"));

    let link = if on("archidekt.com") {
        // archidekt.com/decks/123/name
        match parts.as_slice() {
            ["decks", id, ..] if is_number(id) => Ok(link(Site::Archidekt, id)),
            _ => Err(Error::Unknown),
        }
    } else if on("scryfall.com") {
        // scryfall.com/@someone/decks/<uuid>
        match parts.as_slice() {
            [_, "decks", id, ..] | ["decks", id, ..] if uuid::Uuid::try_parse(id).is_ok() => {
                Ok(link(Site::Scryfall, id))
            }
            _ => Err(Error::Unknown),
        }
    } else if let Some((_, name)) = CLOSED.iter().find(|(domain, _)| on(domain)) {
        Ok(link(Site::Closed(name), ""))
    } else if web {
        Err(Error::Unknown)
    } else {
        // Any word that isn't a site's address could be a card's name.
        return None;
    };
    // Something else than a web page of theirs.
    match scheme.is_none() || web {
        true => Some(link),
        false => Some(Err(Error::Unknown)),
    }
}

/// Archidekt's deck with this id.
pub fn archidekt(id: i64) -> Link {
    link(Site::Archidekt, &id.to_string())
}

/// The page of a deck on Archidekt.
pub fn archidekt_page(id: i64) -> String {
    format!("https://archidekt.com/decks/{id}")
}

/// The Commander decks on Archidekt with a card that have the most views: up to
/// 60, and none if it doesn't know the card. Blocks.
///
/// It takes far fewer of these than of [`fetch`]es before it's [`Error::Busy`].
/// There's no asking for more than one card at a time.
pub fn popular(having: &Having) -> Result<Vec<Listing>, Error> {
    let (what, name) = match having {
        Having::Card(name) => ("cardName", name),
        Having::Commander(name) => ("commanderName", name),
    };
    let url = format!(
        "https://archidekt.com/api/decks/v3/?deckFormat=3&orderBy=-viewCount&pageSize=60\
         &{what}={}",
        crate::model::encode(name)
    );
    let site = Site::Archidekt.name();
    read::archidekt_search(&download(site, &url)?).map_err(|_| Error::Unreadable(site))
}

fn link(site: Site, id: &str) -> Link {
    Link {
        site,
        id: id.to_ascii_lowercase(),
    }
}

fn is_number(id: &str) -> bool {
    (1..=12).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

/// Get a deck from its site. Blocks.
pub fn fetch(link: &Link) -> Result<SiteDeck, Error> {
    let site = link.site.name();
    let deck = match link.site {
        Site::Closed(name) => return Err(Error::Closed(name)),
        Site::Archidekt => {
            let url = format!("https://archidekt.com/api/decks/{}/", link.id);
            read::archidekt(&download(site, &url)?)
        }
        Site::Scryfall => {
            let url = format!("https://api.scryfall.com/decks/{}/export/json", link.id);
            read::scryfall(&download(site, &url)?)
        }
    };
    let deck = deck.map_err(|_| Error::Unreadable(site))?;
    match deck.text.is_empty() {
        true => Err(Error::Empty),
        false => Ok(deck),
    }
}

fn download(site: &'static str, url: &str) -> Result<String, Error> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .user_agent(USER_AGENT)
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .into();
    let failed = |e| match e {
        ureq::Error::StatusCode(401 | 403 | 404) => Error::NotFound(site),
        ureq::Error::StatusCode(429) => Error::Busy(site),
        e => Error::Http(site, Box::new(e)),
    };
    agent
        .get(url)
        .header("Accept", "application/json")
        .call()
        .map_err(failed)?
        .body_mut()
        .with_config()
        .limit(MAX_BYTES)
        .read_to_string()
        .map_err(failed)
}

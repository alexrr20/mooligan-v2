//! Headlines from Magic sites, from the feeds (RSS or Atom) they publish for
//! this. Only the title, link and date of a story are kept; reading it is up
//! to the site.
//!
//! The last headlines are kept in a file, so they show at once and offline.
//! Wizards of the Coast has no feed for magic.wizards.com ([`OFFICIAL_URL`]).

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ids::now_ms;

mod parse;

#[cfg(test)]
mod tests;

/// The official news page, to link to.
pub const OFFICIAL_URL: &str = "https://magic.wizards.com/en/news";

const USER_AGENT: &str = "scrollrack/0.1";
/// The largest feed is around 700 KB, as it has whole articles.
const MAX_FEED_BYTES: u64 = 8 << 20;
/// Stories kept per source.
const KEPT: usize = 20;

/// A site with a feed.
#[derive(Debug)]
pub struct Source {
    /// Also names the source in the cache.
    pub name: &'static str,
    pub url: &'static str,
    /// Only stories in this category, for sites that cover other games too.
    only: Option<&'static str>,
    /// Not stories in any of these categories.
    except: &'static [&'static str],
}

/// EDHREC offers its feed publicly and `robots.txt` allows it, but its terms rule
/// out automated requests: ask them before a public release. The terms of the
/// other sites haven't been reviewed; read them by then too.
pub const SOURCES: &[Source] = &[
    Source {
        name: "MTGGoldfish",
        url: "https://www.mtggoldfish.com/feed",
        only: None,
        except: &[],
    },
    Source {
        name: "MTG Salvation",
        url: "https://www.mtgsalvation.com/news.rss",
        only: None,
        except: &[],
    },
    Source {
        name: "Star City Games",
        url: "https://articles.starcitygames.com/feed/",
        only: Some("Magic: The Gathering"),
        except: &["Sale"],
    },
    Source {
        name: "MTG Arena Zone",
        url: "https://mtgazone.com/feed/",
        only: None,
        except: &[],
    },
    Source {
        name: "EDHREC",
        url: "https://edhrec.com/articles/feed",
        only: None,
        except: &[],
    },
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Story {
    /// Plain text.
    pub title: String,
    /// Always `http://` or `https://`.
    pub url: String,
    /// A [`Source::name`].
    pub source: String,
    /// Unix milliseconds.
    pub published_at: i64,
}

/// What the sources last said.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct News {
    /// Newest first.
    pub stories: Vec<Story>,
    /// When a source last answered, in Unix milliseconds.
    pub fetched_at: i64,
}

impl News {
    /// The newest stories, at most `per_source` from each source so that one
    /// that posts a lot doesn't push out the others.
    pub fn latest(&self, limit: usize, per_source: usize) -> Vec<&Story> {
        let mut taken: HashMap<&str, usize> = HashMap::new();
        self.stories
            .iter()
            .filter(|story| {
                let n = taken.entry(&story.source).or_default();
                *n += 1;
                *n <= per_source
            })
            .take(limit)
            .collect()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("HTTP error: {0}")]
    Http(#[from] ureq::Error),
    #[error("invalid feed: {0}")]
    Xml(#[from] roxmltree::Error),
    #[error("not an RSS or Atom feed, or an empty one")]
    NoStories,
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    /// No source answered; why the first one didn't.
    #[error("{0}")]
    Unavailable(Box<Error>),
}

/// Gets a source's feed.
type Fetch = dyn Fn(&Source) -> Result<String, Error> + Send + Sync;

/// The news, kept in a file. Both methods block.
#[derive(Clone)]
pub struct Feed {
    cache: PathBuf,
    fetch: Arc<Fetch>,
}

impl Feed {
    /// Keeps the news in the file `cache`.
    pub fn new(cache: PathBuf) -> Self {
        Self::with_fetch(cache, download)
    }

    /// Like [`Feed::new`], getting the feeds with `fetch`, for tests.
    pub fn with_fetch(
        cache: PathBuf,
        fetch: impl Fn(&Source) -> Result<String, Error> + Send + Sync + 'static,
    ) -> Self {
        Self {
            cache,
            fetch: Arc::new(fetch),
        }
    }

    /// The news as last fetched, if ever. A damaged file counts as none.
    pub fn cached(&self) -> Option<News> {
        serde_json::from_slice(&fs::read(&self.cache).ok()?).ok()
    }

    /// Ask every source for news and keep it. A source that fails keeps the
    /// stories it had; only if all fail is that an error.
    pub fn refresh(&self) -> Result<News, Error> {
        let answers: Vec<Result<Vec<Story>, Error>> = std::thread::scope(|scope| {
            let requests: Vec<_> = SOURCES
                .iter()
                .map(|source| scope.spawn(|| parse::feed(&(self.fetch)(source)?, source)))
                .collect();
            requests
                .into_iter()
                .map(|r| r.join().unwrap_or(Err(Error::NoStories)))
                .collect()
        });

        let mut old = self.cached().unwrap_or_default().stories;
        let mut stories = Vec::new();
        let mut failure = None;
        let mut answered = false;
        for (source, answer) in SOURCES.iter().zip(answers) {
            match answer {
                Ok(new) => {
                    answered = true;
                    stories.extend(new);
                }
                Err(e) => {
                    eprintln!("news: {}: {e}", source.name);
                    stories.extend(old.extract_if(.., |s| s.source == source.name));
                    failure.get_or_insert(e);
                }
            }
        }
        if let (false, Some(e)) = (answered, failure) {
            return Err(Error::Unavailable(Box::new(e)));
        }
        // Stable, so stories of the same moment keep their feed's order.
        stories.sort_by_key(|s| std::cmp::Reverse(s.published_at));
        let news = News {
            stories,
            fetched_at: now_ms(),
        };
        // It can still be shown.
        if let Err(e) = save(&self.cache, &news) {
            eprintln!("news: can't write {}: {e}", self.cache.display());
        }
        Ok(news)
    }
}

fn save(path: &Path, news: &News) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    // Renamed into place, so another process never reads half a file.
    let tmp = path.with_extension(format!("{}.part", std::process::id()));
    fs::write(&tmp, serde_json::to_vec(news)?)?;
    fs::rename(&tmp, path)
}

fn download(source: &Source) -> Result<String, Error> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .user_agent(USER_AGENT)
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .into();
    Ok(agent
        .get(source.url)
        .header(
            "Accept",
            "application/rss+xml, application/atom+xml, application/xml;q=0.9, text/xml;q=0.8",
        )
        .call()?
        .body_mut()
        .with_config()
        .limit(MAX_FEED_BYTES)
        .read_to_string()?)
}

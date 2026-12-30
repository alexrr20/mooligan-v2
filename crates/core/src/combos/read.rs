//! Getting Commander Spellbook's file, and reading it: some 140,000 combos in
//! 800 MB of JSON (36 MB as it's sent), so one at a time and only the parts
//! that are used.

use std::fmt;
use std::fs::File;
use std::io::{BufReader, Cursor, Read};
use std::path::Path;
use std::time::Duration;

use flate2::bufread::MultiGzDecoder;
use serde::Deserialize;
use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use super::Error;

const URL: &str = "https://json.commanderspellbook.com/variants.json.gz";
const USER_AGENT: &str = "scrollrack/0.1";
const BUF_SIZE: usize = 1 << 20;

/// The file on its way.
pub struct Download {
    /// Tells this version of it from others.
    pub etag: Option<String>,
    /// Its JSON.
    pub body: Box<dyn Read>,
}

/// Where the file comes from.
pub trait Source {
    /// `None` if it's still the version with this tag. Blocks.
    fn get(&self, etag: Option<&str>) -> Result<Option<Download>, Error>;
}

/// The site itself.
pub struct CommanderSpellbook;

impl Source for CommanderSpellbook {
    fn get(&self, etag: Option<&str>) -> Result<Option<Download>, Error> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .user_agent(USER_AGENT)
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            // It's read as it comes, so this is for reading it as well.
            .timeout_recv_body(Some(Duration::from_secs(20 * 60)))
            .build()
            .into();
        let mut request = agent.get(URL).header("Accept", "application/json");
        if let Some(etag) = etag {
            request = request.header("If-None-Match", etag);
        }
        let response = request.call().map_err(|e| match e {
            ureq::Error::StatusCode(429) => Error::Busy,
            e => Error::Http(Box::new(e)),
        })?;
        if response.status() == 304 {
            return Ok(None);
        }
        let etag = (response.headers().get("etag"))
            .and_then(|tag| tag.to_str().ok())
            .map(str::to_string);
        Ok(Some(Download {
            etag,
            body: unzipped(response.into_body().into_reader())?,
        }))
    }
}

/// A copy of the file, gzipped or not.
pub fn open_file(path: &Path) -> Result<Download, Error> {
    Ok(Download {
        etag: None,
        body: unzipped(File::open(path)?)?,
    })
}

/// The file is gzipped, and so may be how it's sent.
pub(super) fn unzipped(body: impl Read + 'static) -> Result<Box<dyn Read>, Error> {
    let mut body = BufReader::with_capacity(BUF_SIZE, body);
    // They may not come at once.
    let mut start = Vec::new();
    body.by_ref().take(2).read_to_end(&mut start)?;
    let zipped = start == [0x1f, 0x8b];
    let body = Cursor::new(start).chain(body);
    Ok(match zipped {
        true => Box::new(MultiGzDecoder::new(body)),
        false => Box::new(body),
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Variant {
    pub id: String,
    pub uses: Vec<Use>,
    #[serde(default)]
    pub requires: Vec<Require>,
    #[serde(default)]
    pub produces: Vec<Produce>,
    pub identity: String,
    pub mana_needed: Option<String>,
    pub easy_prerequisites: Option<String>,
    pub notable_prerequisites: Option<String>,
    pub description: Option<String>,
    pub popularity: Option<u32>,
    #[serde(default)]
    pub legalities: std::collections::HashMap<String, bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Use {
    pub card: UsedCard,
    #[serde(default)]
    pub must_be_commander: bool,
    #[serde(default = "one")]
    pub quantity: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UsedCard {
    pub oracle_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Require {
    pub template: Template,
    #[serde(default)]
    pub must_be_commander: bool,
    #[serde(default = "one")]
    pub quantity: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Template {
    pub id: i64,
    pub name: String,
    pub scryfall_query: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct Produce {
    pub feature: Feature,
}

#[derive(Debug, Deserialize)]
pub(super) struct Feature {
    pub name: String,
    /// `S` for what a combo is for, `C` for what depends on the rest of the
    /// deck; the others are steps on the way.
    pub status: Option<String>,
}

fn one() -> u32 {
    1
}

/// Hand every combo in the file to `each`. Returns when the file was made.
pub(super) fn variants(
    body: impl Read,
    each: &mut dyn FnMut(Variant) -> Result<(), Error>,
) -> Result<Option<String>, Error> {
    let mut failed = None;
    let body = BufReader::with_capacity(BUF_SIZE, body);
    let mut json = serde_json::Deserializer::from_reader(body);
    let read = json.deserialize_map(Whole {
        each,
        failed: &mut failed,
    });
    // It stops the reading with an error of its own.
    if let Some(e) = failed {
        return Err(e);
    }
    let made = read?;
    json.end()?;
    Ok(made)
}

struct Whole<'a> {
    each: &'a mut dyn FnMut(Variant) -> Result<(), Error>,
    failed: &'a mut Option<Error>,
}

impl<'de> Visitor<'de> for Whole<'_> {
    type Value = Option<String>;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("an object with Commander Spellbook's combos")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut made = None;
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "timestamp" => made = map.next_value()?,
                "variants" => map.next_value_seed(Variants {
                    each: &mut *self.each,
                    failed: &mut *self.failed,
                })?,
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(made)
    }
}

struct Variants<'a> {
    each: &'a mut dyn FnMut(Variant) -> Result<(), Error>,
    failed: &'a mut Option<Error>,
}

impl<'de> DeserializeSeed<'de> for Variants<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, json: D) -> Result<(), D::Error> {
        json.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for Variants<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a list of combos")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while let Some(variant) = seq.next_element()? {
            if let Err(e) = (self.each)(variant) {
                *self.failed = Some(e);
                return Err(serde::de::Error::custom("a combo couldn't be kept"));
            }
        }
        Ok(())
    }
}

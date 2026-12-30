//! Downloading bulk files from Scryfall.

use std::fs::{self, File};
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use super::{BulkKind, Error};

const BULK_INDEX_URL: &str = "https://api.scryfall.com/bulk-data";
/// Scryfall requires a descriptive User-Agent and an Accept header.
pub(super) const USER_AGENT: &str = "scrollrack/0.1";
pub(super) const ACCEPT: &str = "application/json";
/// Scryfall asks for 50–100 ms between API requests.
const REQUEST_SPACING: Duration = Duration::from_millis(100);

#[derive(Debug, Deserialize)]
struct BulkIndex {
    data: Vec<BulkEntry>,
}

#[derive(Debug, Deserialize)]
struct BulkEntry {
    #[serde(rename = "type")]
    kind: String,
    updated_at: String,
    /// Plain JSON array. Scryfall used to serve this; as of late 2026 the index
    /// only lists the gzipped JSON Lines file below.
    download_uri: Option<String>,
    /// Gzipped JSON Lines, one card object per line.
    jsonl_download_uri: Option<String>,
}

pub(super) fn download(kind: BulkKind, dest_dir: &Path) -> Result<PathBuf, Error> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .build()
        .into();

    let index: BulkIndex = agent
        .get(BULK_INDEX_URL)
        .header("User-Agent", USER_AGENT)
        .header("Accept", ACCEPT)
        .call()?
        .body_mut()
        .read_json()?;

    let ty = kind.scryfall_type();
    let entry = index
        .data
        .into_iter()
        .find(|e| e.kind == ty)
        .ok_or(Error::BulkTypeNotFound(ty))?;

    // Prefer the gzipped JSONL file: ~6x smaller on disk and over the wire.
    // It is stored compressed; `import_file` decompresses while streaming.
    let (url, ext) = match (entry.jsonl_download_uri, entry.download_uri) {
        (Some(url), _) => (url, "jsonl.gz"),
        (None, Some(url)) => (url, "json"),
        (None, None) => return Err(Error::NoDownloadUri(ty)),
    };
    let name = file_name(ty, &entry.updated_at, ext);
    let dest = dest_dir.join(&name);
    if dest.is_file() {
        return Ok(dest);
    }

    std::thread::sleep(REQUEST_SPACING);
    fs::create_dir_all(dest_dir)?;
    let tmp = dest_dir.join(format!("{name}.part"));
    let result = fetch_to(&agent, &url, &tmp);
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::rename(&tmp, &dest)?;
    remove_stale(dest_dir, ty, &name);
    Ok(dest)
}

/// Stream `url` into a new file at `path`. The body is gunzipped by ureq if the
/// server sends it compressed.
pub(crate) fn fetch_to(agent: &ureq::Agent, url: &str, path: &Path) -> Result<(), Error> {
    let response = agent
        .get(url)
        .header("User-Agent", USER_AGENT)
        .header("Accept", ACCEPT)
        .call()?;
    let mut body = response.into_body().into_reader();
    let mut out = BufWriter::with_capacity(1 << 20, File::create(path)?);
    io::copy(&mut body, &mut out)?;
    let file = out.into_inner().map_err(|e| e.into_error())?;
    file.sync_all()?;
    Ok(())
}

/// `default_cards` + `2026-12-07T10:04:31.123+00:00` + `jsonl.gz`
/// → `default_cards-20261207T100431.jsonl.gz`.
/// Only the date and time down to the second are kept; they are
/// filesystem-safe and sort chronologically.
pub(super) fn file_name(ty: &str, updated_at: &str, ext: &str) -> String {
    let stamp: String = updated_at
        .chars()
        .take_while(|c| *c != '.' && *c != '+' && *c != 'Z')
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    format!("{ty}-{stamp}.{ext}")
}

/// Best-effort removal of older bulk files of the same type, so repeated
/// downloads don't pile up hundreds of MB each.
fn remove_stale(dir: &Path, ty: &str, keep: &str) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let prefix = format!("{ty}-");
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let ext_ok = [".json", ".jsonl.gz", ".part"]
            .iter()
            .any(|e| name.ends_with(e));
        let ours = name.starts_with(&prefix) && ext_ok;
        if ours && name != keep {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_name_from_updated_at() {
        assert_eq!(
            file_name("default_cards", "2026-12-07T10:04:31.123+00:00", "jsonl.gz"),
            "default_cards-20261207T100431.jsonl.gz"
        );
        assert_eq!(
            file_name("oracle_cards", "2026-12-07T10:04:31+00:00", "json"),
            "oracle_cards-20261207T100431.json"
        );
    }
}

//! Scryfall's set list (`GET /sets`), for the `sets` table.

use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, params};
use serde::Deserialize;

use super::Error;
use super::download::{ACCEPT, USER_AGENT};

const SETS_URL: &str = "https://api.scryfall.com/sets";
const PREFIX: &str = "sets-";
const EXT: &str = ".json";

/// Scryfall's set list object. `/sets` returns every set in one page.
#[derive(Debug, Deserialize)]
struct SetList {
    data: Vec<Set>,
}

#[derive(Debug, Deserialize)]
struct Set {
    code: String,
    name: String,
    set_type: String,
    released_at: Option<String>,
    block_code: Option<String>,
    parent_set_code: Option<String>,
    #[serde(default)]
    digital: bool,
    #[serde(default)]
    card_count: i64,
    icon_svg_uri: Option<String>,
}

pub(super) fn download_sets(dest_dir: &Path) -> Result<PathBuf, Error> {
    let name = format!("{PREFIX}{}{EXT}", today_utc());
    let dest = dest_dir.join(&name);
    // One set list a day is plenty; don't hit the API again.
    if dest.is_file() {
        return Ok(dest);
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .timeout_recv_body(Some(Duration::from_secs(60)))
        .build()
        .into();
    let body = agent
        .get(SETS_URL)
        .header("User-Agent", USER_AGENT)
        .header("Accept", ACCEPT)
        .call()?
        .body_mut()
        .with_config()
        .limit(64 << 20)
        .read_to_vec()?;
    // Validate before replacing anything.
    serde_json::from_slice::<SetList>(&body)?;

    fs::create_dir_all(dest_dir)?;
    let tmp = dest_dir.join(format!("{name}.part"));
    fs::write(&tmp, &body)?;
    fs::rename(&tmp, &dest)?;
    for old in sets_files(dest_dir) {
        if old != dest {
            let _ = fs::remove_file(old);
        }
    }
    Ok(dest)
}

/// `sets-*.json` files in `dir`, newest (by name, i.e. date) last.
fn sets_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(PREFIX) && n.ends_with(EXT))
        })
        .collect();
    out.sort();
    out
}

pub(super) fn newest_sets_file(dir: &Path) -> Option<PathBuf> {
    sets_files(dir).pop()
}

pub(super) fn import_sets(conn: &mut Connection, path: &Path) -> Result<usize, Error> {
    let list: SetList = serde_json::from_reader(BufReader::new(File::open(path)?))?;
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM sets", [])?;
    let mut n = 0;
    {
        let mut insert = tx.prepare(
            "INSERT OR REPLACE INTO sets
                 (code, name, set_type, released_at, block_code, parent_set_code,
                  digital, card_count, icon_svg_uri)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?;
        let lower = |s: &Option<String>| s.as_deref().map(str::to_ascii_lowercase);
        for s in &list.data {
            insert.execute(params![
                s.code.to_ascii_lowercase(),
                s.name,
                s.set_type,
                s.released_at,
                lower(&s.block_code),
                lower(&s.parent_set_code),
                s.digital,
                s.card_count,
                s.icon_svg_uri,
            ])?;
            n += 1;
        }
        let source = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        tx.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('catalog.sets_source_file', ?1)",
            [source],
        )?;
    }
    super::note_import(&tx, "catalog.sets_imported_at")?;
    tx.commit()?;
    Ok(n)
}

/// Today's UTC date as `YYYYMMDD`.
fn today_utc() -> String {
    crate::date::format_ymd(crate::date::today()).replace('-', "")
}

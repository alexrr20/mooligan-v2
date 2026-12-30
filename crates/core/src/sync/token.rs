//! Where the sign-in token is kept: the system keychain, not the database,
//! so a copied or backed-up database doesn't carry access to the account.

use std::path::{Path, PathBuf};

use crate::ids;

/// Set to `file` to keep tokens in a file only the user can read, next to the
/// user database. For systems without a keychain, and for tests.
pub const STORE_ENV: &str = "SCROLLRACK_TOKEN_STORE";

const SERVICE: &str = "Scroll Rack";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the system keychain refused: {0}")]
    Keychain(#[from] keyring::Error),
    #[error("can't use the token file {path}: {source}")]
    File {
        path: PathBuf,
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenStore {
    Keychain,
    /// Tokens are files in this directory.
    Files(PathBuf),
}

/// A fresh name to store a token under. One per sign-in: two databases on
/// one computer can be signed in separately.
pub fn new_key() -> String {
    ids::new_id()
}

impl TokenStore {
    /// The store for the user database at `user_db`, as [`STORE_ENV`] says.
    pub fn for_database(user_db: &Path) -> TokenStore {
        match std::env::var(STORE_ENV).as_deref() {
            Ok("file") => TokenStore::Files(
                user_db
                    .parent()
                    .map_or_else(PathBuf::new, Path::to_path_buf),
            ),
            _ => TokenStore::Keychain,
        }
    }

    pub fn save(&self, key: &str, token: &str) -> Result<(), Error> {
        match self {
            TokenStore::Keychain => Ok(entry(key)?.set_password(token)?),
            TokenStore::Files(dir) => {
                let path = file(dir, key);
                write_private(&path, token).map_err(|source| Error::File { path, source })
            }
        }
    }

    pub fn load(&self, key: &str) -> Result<Option<String>, Error> {
        match self {
            TokenStore::Keychain => match entry(key)?.get_password() {
                Ok(token) => Ok(Some(token)),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(e) => Err(e.into()),
            },
            TokenStore::Files(dir) => {
                let path = file(dir, key);
                match std::fs::read_to_string(&path) {
                    Ok(token) => Ok(Some(token)),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                    Err(source) => Err(Error::File { path, source }),
                }
            }
        }
    }

    /// Fine if there's none.
    pub fn delete(&self, key: &str) -> Result<(), Error> {
        match self {
            TokenStore::Keychain => match entry(key)?.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(e) => Err(e.into()),
            },
            TokenStore::Files(dir) => {
                let path = file(dir, key);
                match std::fs::remove_file(&path) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                        Err(Error::File { path, source: e })
                    }
                    _ => Ok(()),
                }
            }
        }
    }
}

fn file(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("token-{key}"))
}

fn entry(key: &str) -> Result<keyring::Entry, Error> {
    Ok(keyring::Entry::new(SERVICE, key)?)
}

/// Replace the file at `path`, readable by this user only.
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    // A new file, so it can't keep wider permissions an old one had.
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    options.open(path)?.write_all(text.as_bytes())
}

//! Where the apps keep their data unless told otherwise.

use std::path::PathBuf;

/// The card catalog's default path. The user database and the caches go next
/// to it.
///
/// Debug builds use `data/` in the directory they're started in, so that
/// development stays apart from an installed app. A released app can be
/// started from anywhere (Finder starts it in `/`), so it uses the system's
/// place for application data.
pub fn default_catalog() -> PathBuf {
    let dir = if cfg!(debug_assertions) {
        None
    } else {
        system_data_dir()
    };
    dir.unwrap_or_else(|| PathBuf::from("data"))
        .join("scrollrack.sqlite")
}

/// `~/Library/Application Support/Scroll Rack` on macOS, `scrollrack` in the
/// XDG data dir on Linux, `%LOCALAPPDATA%\scrollrack\data` on Windows (the
/// folder above it has the image cache). `None` if there's no home directory.
fn system_data_dir() -> Option<PathBuf> {
    // The XDG specification says to ignore relative paths.
    let env = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let home = || std::env::home_dir().filter(|p| p.is_absolute());
    if cfg!(target_os = "macos") {
        home().map(|h| h.join("Library/Application Support/Scroll Rack"))
    } else if cfg!(target_os = "windows") {
        env("LOCALAPPDATA").map(|d| d.join("scrollrack").join("data"))
    } else {
        env("XDG_DATA_HOME")
            .or_else(|| home().map(|h| h.join(".local/share")))
            .map(|d| d.join("scrollrack"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_data_dir_does_not_depend_on_where_the_app_starts() {
        let dir = system_data_dir().expect("a home directory");
        assert!(dir.is_absolute(), "{}", dir.display());
    }
}

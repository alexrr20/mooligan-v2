//! How the user likes the app: small values by name, kept in the user
//! database's `user_meta`. They stay on this device, sync leaves them alone.

use rusqlite::{Connection, OptionalExtension as _};

/// Sets the names apart from what else is in `user_meta`.
const PREFIX: &str = "setting.";

/// `None` if it was never set.
pub fn get(conn: &Connection, name: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT value FROM user_meta WHERE key = ?1",
        [format!("{PREFIX}{name}")],
        |r| r.get(0),
    )
    .optional()
}

pub fn set(conn: &Connection, name: &str, value: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO user_meta (key, value) VALUES (?1, ?2)",
        [format!("{PREFIX}{name}").as_str(), value],
    )?;
    Ok(())
}

pub fn remove(conn: &Connection, name: &str) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM user_meta WHERE key = ?1",
        [format!("{PREFIX}{name}")],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    #[test]
    fn values_are_kept_by_name() {
        let conn = db::open_user_in_memory().unwrap();
        assert_eq!(get(&conn, "layout").unwrap(), None);
        set(&conn, "layout", "grid").unwrap();
        set(&conn, "layout", "list").unwrap();
        assert_eq!(get(&conn, "layout").unwrap().as_deref(), Some("list"));
        remove(&conn, "layout").unwrap();
        assert_eq!(get(&conn, "layout").unwrap(), None);
        // Not the schema's own.
        assert_eq!(get(&conn, "schema_version").unwrap(), None);
    }
}

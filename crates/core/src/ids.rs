//! Row ids and timestamps for user data.
//!
//! User rows are created on the client and later synced, so ids are UUIDv7
//! (time-ordered, generated locally, never auto-increment) and timestamps
//! are Unix milliseconds (UTC).

use std::time::{SystemTime, UNIX_EPOCH};

/// A new UUIDv7 in its lowercase hyphenated form.
pub fn new_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// Current time in Unix milliseconds.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids_are_unique_and_ordered() {
        let a = super::new_id();
        let b = super::new_id();
        assert_ne!(a, b);
        assert_eq!(a.len(), 36);
        assert!(a < b, "UUIDv7 sorts by creation time");
        assert!(super::now_ms() > 1_700_000_000_000);
    }
}

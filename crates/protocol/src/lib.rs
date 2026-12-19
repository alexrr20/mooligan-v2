//! What the app and the server say to each other: JSON over HTTP.
//!
//! | Request | Body | Response |
//! |---|---|---|
//! | `GET /health` | | 200 |
//! | `POST /v1/auth/code` | [`CodeRequest`] | 204, whether or not an account exists |
//! | `POST /v1/auth/verify` | [`VerifyRequest`] | [`VerifyResponse`] |
//! | `POST /v1/auth/logout` | | 204 |
//! | `GET /v1/account` | | [`Account`] |
//! | `DELETE /v1/account` | | 204; the account and all its data are gone |
//! | `GET /v1/export` | | [`Export`]: everything the server keeps for the account |
//! | `GET /v1/devices` | | [`Device`] list, most recently used first |
//! | `DELETE /v1/devices/{id}` | | 204 |
//! | `POST /v1/sync` | [`SyncRequest`] | [`SyncResponse`] |
//!
//! Every `/v1` request carries [`VERSION_HEADER`]. All but the two `auth`
//! requests that sign in need `Authorization: Bearer <token>`. Failures are
//! an [`ErrorBody`] with the status of its [`ErrorCode::status`].
//!
//! # Sync
//!
//! A request pushes at most one [`Batch`] and returns the account's rows that
//! changed after `cursor`, the batch's own included. The server does both in
//! one transaction, so the client knows the rows already reflect its batch.
//!
//! - A batch is applied at most once: the server remembers batch ids and
//!   ignores the changes of one it has seen.
//! - Every changed row gets a new version, unique within the account and
//!   greater than any before it. The cursor is the last version a client
//!   has. Rows come in version order; with `more`, the client asks again
//!   from the new cursor (with no batch).
//! - Collection changes are deltas that add up, the result kept within
//!   `0..=`[`MAX_QUANTITY`]. Deck slots and deck fields are absolute: the
//!   last write to arrive wins. A deleted deck stays deleted, and changes to
//!   it or its cards are ignored.
//! - A slot reaching 0 is still reported, with quantity 0. One that was
//!   never there stays absent: setting it to 0, or removing copies of it,
//!   changes nothing.
//! - Restoring the server from a backup changes the epoch. A request with
//!   another epoch, or a cursor past the account's last version, is refused
//!   with [`ErrorCode::Resync`]; the latter also changes the epoch of the
//!   account (and only its).

pub mod validate;

use serde::{Deserialize, Deserializer, Serialize};

/// Raised when old clients or servers can no longer understand new ones.
pub const PROTOCOL_VERSION: u32 = 1;
/// Request header with the client's [`PROTOCOL_VERSION`].
pub const VERSION_HEADER: &str = "x-mooligan-protocol";

/// Most copies in one slot.
pub const MAX_QUANTITY: i64 = 1_000_000;
/// Most changes in one [`Batch`], counting decks, deck cards and collection.
pub const MAX_BATCH_CHANGES: usize = 2_000;
/// Most rows in one [`SyncResponse`], likewise.
pub const MAX_PAGE_ROWS: usize = 5_000;
/// Largest request body the server reads.
pub const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
/// In characters.
pub const MAX_DECK_NAME: usize = 500;
/// In characters.
pub const MAX_DECK_DESCRIPTION: usize = 20_000;
/// In characters.
pub const MAX_DEVICE_NAME: usize = 100;
/// Storage per account. A batch that would grow the account past one of
/// these is refused with [`ErrorCode::AccountFull`]; removals always go
/// through.
///
/// Decks not deleted.
pub const MAX_DECKS: i64 = 2_000;
/// Decks ever made, deleted ones included: the server keeps a small marker
/// for each so other devices hear of the deletion.
pub const MAX_DECK_RECORDS: i64 = 20_000;
/// Slots with cards in them, over all the decks.
pub const MAX_DECK_SLOTS: i64 = 200_000;
/// Slots over all the decks, emptied ones included: the server keeps those
/// so other devices hear of the removal (until the deck is deleted).
pub const MAX_DECK_SLOT_RECORDS: i64 = 400_000;
/// Collection entries with cards in them (printing, finish, condition and
/// language).
pub const MAX_COLLECTION_ENTRIES: i64 = 200_000;
/// Collection entries, emptied ones included, which the server keeps for
/// the same reason.
pub const MAX_COLLECTION_RECORDS: i64 = 400_000;
/// Digits in a sign-in code.
pub const CODE_LENGTH: usize = 6;

/// `deck_cards.board` keys.
pub const BOARDS: &[&str] = &["commander", "companion", "main", "side", "maybe"];
/// `collection_cards.finish` keys.
pub const FINISHES: &[&str] = &["nonfoil", "foil", "etched"];
/// `collection_cards.condition` keys.
pub const CONDITIONS: &[&str] = &["nm", "lp", "mp", "hp", "dmg"];

// ---------------------------------------------------------------------------
// Accounts

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeRequest {
    pub email: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyRequest {
    pub email: String,
    pub code: String,
    /// What to call this device in the device list.
    pub device_name: String,
}

/// Deliberately not `Debug`: it holds the token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyResponse {
    pub token: String,
    pub account: Account,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub email: String,
    /// Decks on the server, deleted ones not counted.
    pub decks: u64,
    /// Cards in the collection on the server, counting every copy.
    pub collection_copies: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// Unix ms.
    pub created_at: i64,
    /// Unix ms.
    pub last_used_at: i64,
    /// The device asking.
    pub current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: ErrorCode,
    /// For logs and as a fallback; clients word known codes themselves.
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The request makes no sense: a bug, or a tampered client.
    Invalid,
    InvalidEmail,
    /// Wrong, expired or used up.
    InvalidCode,
    /// Missing, unknown or signed-out token.
    Unauthorized,
    NotFound,
    RateLimited,
    /// The client's protocol version isn't supported.
    UpdateRequired,
    /// The email couldn't be sent.
    EmailFailed,
    /// The server's data was restored from a backup since the client's last
    /// sync: its cursor and its record of what the server has are out of
    /// date. Nothing in the request was applied. The client asks for
    /// everything from cursor 0 (without an epoch), merges it, and sends again
    /// whatever the server turns out not to have.
    Resync,
    /// The batch would go past a storage limit, such as [`MAX_DECKS`]. Nothing
    /// in it was applied; send a smaller one.
    AccountFull,
    Internal,
    /// A code this version doesn't know.
    #[serde(other)]
    Unknown,
}

impl ErrorCode {
    /// The HTTP status it's sent with.
    pub fn status(self) -> u16 {
        match self {
            ErrorCode::Invalid | ErrorCode::InvalidEmail | ErrorCode::InvalidCode => 400,
            ErrorCode::Unauthorized => 401,
            ErrorCode::AccountFull => 403,
            ErrorCode::Resync => 409,
            ErrorCode::NotFound => 404,
            ErrorCode::UpdateRequired => 426,
            ErrorCode::RateLimited => 429,
            ErrorCode::EmailFailed => 502,
            ErrorCode::Internal | ErrorCode::Unknown => 500,
        }
    }
}

// ---------------------------------------------------------------------------
// Sync

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncRequest {
    /// The last version this client has; 0 for none.
    pub cursor: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<Batch>,
    /// The [`SyncResponse::epoch`] the cursor is from; none before the first
    /// answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Batch {
    /// Random UUID; the same on every retry.
    pub id: String,
    pub changes: Changes,
}

/// Each deck and slot appears at most once. The server applies decks first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Changes {
    pub decks: Vec<DeckChange>,
    pub deck_cards: Vec<DeckCardChange>,
    pub collection: Vec<CollectionChange>,
}

impl Changes {
    pub fn len(&self) -> usize {
        self.decks.len() + self.deck_cards.len() + self.collection.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A new, edited or deleted deck. Absent fields are unchanged; a new deck
/// (an id the server hasn't seen) has at least a name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeckChange {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `Some(None)` (JSON `null`) clears it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub format: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub deleted: bool,
    /// Unix ms, by the client's clock. Only used for a new deck.
    pub created_at: i64,
}

/// Tells an absent field (`None`, from `default`) from `null`.
fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::deserialize(d).map(Some)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeckCardChange {
    pub deck_id: String,
    pub board: String,
    pub card_id: String,
    pub oracle_id: String,
    /// The new quantity; 0 removes the card.
    pub quantity: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionChange {
    pub card_id: String,
    pub finish: String,
    pub condition: String,
    pub lang: String,
    pub oracle_id: String,
    /// Copies added (or removed, if negative); never 0.
    pub delta: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncResponse {
    /// Version of the last row returned, or the request's if there's none.
    pub cursor: i64,
    /// There are rows after `cursor`.
    pub more: bool,
    /// Changes when the server's data is restored from a backup: cursors from
    /// before mean nothing after. Opaque, and per account.
    #[serde(default)]
    pub epoch: String,
    pub decks: Vec<DeckRow>,
    pub deck_cards: Vec<DeckCardRow>,
    pub collection: Vec<CollectionRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeckRow {
    pub id: String,
    pub name: String,
    pub format: Option<String>,
    pub description: String,
    pub deleted: bool,
    /// Unix ms.
    pub created_at: i64,
    /// Unix ms, by the server's clock.
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeckCardRow {
    pub deck_id: String,
    pub board: String,
    pub card_id: String,
    pub oracle_id: String,
    pub quantity: i64,
    /// Unix ms, by the server's clock.
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionRow {
    pub card_id: String,
    pub finish: String,
    pub condition: String,
    pub lang: String,
    pub oracle_id: String,
    pub quantity: i64,
    /// Unix ms, by the server's clock.
    pub updated_at: i64,
}

// ---------------------------------------------------------------------------
// Export

/// What `GET /v1/export` returns: the account, its devices, and its decks and
/// collection as they are now (without deleted decks or empty slots).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Export {
    pub account: Account,
    /// Unix ms.
    pub created_at: i64,
    pub devices: Vec<Device>,
    pub decks: Vec<DeckRow>,
    pub deck_cards: Vec<DeckCardRow>,
    pub collection: Vec<CollectionRow>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_tells_absent_from_null() {
        let parse = |json: &str| serde_json::from_str::<DeckChange>(json).unwrap().format;
        assert_eq!(parse(r#"{"id":"d","created_at":0}"#), None);
        assert_eq!(
            parse(r#"{"id":"d","created_at":0,"format":null}"#),
            Some(None)
        );
        let cleared = DeckChange {
            id: "d".into(),
            name: None,
            format: Some(None),
            description: None,
            deleted: false,
            created_at: 0,
        };
        let json = serde_json::to_string(&cleared).unwrap();
        assert_eq!(
            serde_json::from_str::<DeckChange>(&json).unwrap(),
            cleared,
            "{json}"
        );
    }

    #[test]
    fn unknown_error_codes_are_read() {
        let body: ErrorBody = serde_json::from_str(r#"{"code":"new_one","message":""}"#).unwrap();
        assert_eq!(body.code, ErrorCode::Unknown);
    }
}

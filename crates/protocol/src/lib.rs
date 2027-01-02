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
//! | `GET /v1/social` | | [`Social`]: profile, friends, requests, blocks |
//! | `PUT /v1/profile` | [`ProfileUpdate`] | [`Profile`] |
//! | `POST /v1/friends/requests` | [`NewFriendRequest`] | [`FriendRequestSent`] |
//! | `POST /v1/friends/requests/{id}/accept` | | 204; now friends |
//! | `DELETE /v1/friends/requests/{id}` | | 204; declines theirs or cancels yours |
//! | `DELETE /v1/friends/{id}` | | 204 |
//! | `POST /v1/friends/{id}/collection` | [`FriendCollectionRequest`] | [`FriendCollectionPage`] |
//! | `PUT /v1/blocks/{id}` | | 204 |
//! | `DELETE /v1/blocks/{id}` | | 204 |
//! | `POST /v1/decks/public` | [`PublicDecksRequest`] | [`PublicDecksPage`] |
//! | `GET /v1/people/{id}/decks/{deck}` | | [`PublicDeck`]; counts as a view |
//! | `PUT /v1/people/{id}/decks/{deck}/like` | | [`DeckStats`] |
//! | `DELETE /v1/people/{id}/decks/{deck}/like` | | [`DeckStats`] |
//! | `GET /v1/people/{id}/decks/{deck}/comments` | | [`CommentsPage`]; `?before=` for older ones |
//! | `POST /v1/people/{id}/decks/{deck}/comments` | [`NewComment`] | [`Comment`] |
//! | `DELETE /v1/people/{id}/decks/{deck}/comments/{comment}` | | 204 |
//!
//! Every `/v1` request carries [`VERSION_HEADER`]. The server answers apps from
//! [`MIN_PROTOCOL_VERSION`] up to its own version; any other is refused with
//! [`ErrorCode::UpdateRequired`]. All but the two `auth`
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
//! - The categories of a card in a deck are absolute too, all of them at once.
//!   They belong to the card, whatever its printings and boards, and may be
//!   there for one that isn't in the deck (any more). None left is still
//!   reported, as an empty list. Deleting the deck drops them.
//! - Groups and the cards in them follow the rules of decks and their cards.
//!   What a group's cards may be, given the collection, is up to the clients.
//! - Restoring the server from a backup changes the epoch. A request with
//!   another epoch, or a cursor past the account's last version, is refused
//!   with [`ErrorCode::Resync`]; the latter also changes the epoch of the
//!   account (and only its).
//!
//! # Friends
//!
//! `{id}` in the paths above is the other person's account id, as
//! [`Social`] lists it. Nobody sees anyone's email address: people find each
//! other by [`Profile::username`], and only someone with a username can send
//! a friend request.
//!
//! - **Requests.** Sending one to someone who already asked you makes you
//!   friends at once. Sending one twice, or to a friend, changes nothing.
//!   Declining, cancelling, removing a friend and unblocking answer 204 even
//!   when there was nothing to undo, so a retry is harmless.
//! - **Blocking** someone ends the friendship and drops the requests between
//!   you, both ways. They aren't told: their new requests look sent to
//!   them, and you never see those. Unblocking drops any such request, so
//!   none surface. You can't send a request to someone you block
//!   ([`ErrorCode::Blocked`]).
//! - **Collections** are private by default. With
//!   [`Visibility::Friends`], every friend can read yours, never change it.
//!   Its groups go with it, whatever they hold: there's no setting of theirs.
//!   The server checks friendship and visibility on every read; a collection
//!   you may not read is [`ErrorCode::NotFound`], whatever the reason, and a
//!   client then deletes its copy.
//! - A friend's collection is read like a sync with no batch: rows with a
//!   version above the cursor, in version order and pages, removed entries
//!   as quantity 0, and groups and their cards likewise. Cards may come before
//!   the group they're in. [`SharedCollection`] in [`Social`] tells whether there's
//!   anything new. The epoch is the friend's; a stale one, or a cursor past
//!   the friend's last version, is refused with [`ErrorCode::Resync`] (the
//!   friend's epoch isn't changed). Reading from cursor 0 returns the whole
//!   collection: a client replaces its copy with it.
//! - Deleting an account removes its friendships, requests and blocks.
//!
//! # Public decks
//!
//! Decks are private until their owner makes them public, a field of the deck
//! that syncs like its name. A public deck is there for everyone with an
//! account, friend or not, to read, like and comment on, but only the owner
//! changes it. `{id}` in the paths above is the owner's account id: deck ids
//! are unique within an account only.
//!
//! - A deck that's private, deleted, or whose owner has no username isn't
//!   there for anyone else, and neither is one with a block between its owner
//!   and the reader, whichever of them blocks. All of these are
//!   [`ErrorCode::NotFound`], whatever the reason.
//! - **Views** are counted when someone reads the deck: once a day for each
//!   person, and never for the owner. Who looked isn't kept.
//! - **Likes** are one for each person, not on their own decks. Liking twice
//!   or taking back a like that isn't there changes nothing. Only the number
//!   is told, to the owner too.
//! - **Comments** need a username, and carry it. Their id is made up by the
//!   client, so that sending one again after a lost answer doesn't post it
//!   twice. The author and the deck's owner can delete one; deleting one
//!   that's gone answers 204. Comments of people the owner blocks are
//!   shown to nobody, and those of people the reader blocks not to them.
//! - Making a deck private keeps its views, likes and comments for when it's
//!   public again. Deleting the deck deletes them. Deleting an account also
//!   deletes the likes and comments it left on others' decks.

pub mod validate;

use serde::{Deserialize, Deserializer, Serialize};

/// Raised with every change, also those older apps can ignore: the server
/// would drop what it doesn't know, so it refuses apps newer than itself.
/// `docs/UPDATES_PLAN.md` ("Changing the protocol") says how to change it
/// without stopping anyone's sync.
///
/// - 2: groups. A server that ignored them would look like it had them.
/// - 3: a deck slot has a finish, which is part of what identifies it.
/// - 4: decks have banners. As with groups, ignoring them would lose them.
/// - 5: likewise for what part of a banner shows.
/// - 6: likewise for whether a deck is public.
/// - 7: likewise for the bracket picked for a deck.
/// - 8: categories of a deck's cards. Apps of version 7 ignore them, and ask
///   for them once they know better.
pub const PROTOCOL_VERSION: u32 = 8;
/// The oldest version the server still answers. Raised when what those apps
/// say or expect can't be told apart or served any more, which stops their
/// sync until they update.
pub const MIN_PROTOCOL_VERSION: u32 = 7;
/// Request header with the client's [`PROTOCOL_VERSION`].
pub const VERSION_HEADER: &str = "x-scrollrack-protocol";

/// Most copies in one slot.
pub const MAX_QUANTITY: i64 = 1_000_000;
/// Most changes in one [`Batch`], of every kind together.
pub const MAX_BATCH_CHANGES: usize = 2_000;
/// Most rows in one [`SyncResponse`], likewise.
pub const MAX_PAGE_ROWS: usize = 5_000;
/// Largest request body the server reads.
pub const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
/// In characters.
pub const MAX_DECK_NAME: usize = 500;
/// See [`DeckChange::banner_position`].
pub const MAX_BANNER_POSITION: i64 = 1000;
/// Commander brackets, by number.
pub const BRACKETS: std::ops::RangeInclusive<i64> = 1..=5;
/// In characters.
pub const MAX_DECK_DESCRIPTION: usize = 20_000;
/// In characters.
pub const MAX_GROUP_NAME: usize = 100;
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
/// Characters in the name of a category.
pub const MAX_CATEGORY_NAME: usize = 40;
/// Categories of one card in a deck.
pub const MAX_CARD_CATEGORIES: usize = 20;
/// Cards with categories over all the decks, those that have none left
/// included: the server keeps these so other devices hear of it (until the
/// deck is deleted).
pub const MAX_DECK_CATEGORY_RECORDS: i64 = 200_000;
/// Groups not deleted.
pub const MAX_GROUPS: i64 = 1_000;
/// Groups ever made, deleted ones included, as for decks.
pub const MAX_GROUP_RECORDS: i64 = 10_000;
/// Entries with cards in them, over all the groups.
pub const MAX_GROUP_CARDS: i64 = 200_000;
/// Entries over all the groups, emptied ones included, as for decks.
pub const MAX_GROUP_CARD_RECORDS: i64 = 400_000;
/// Digits in a sign-in code.
pub const CODE_LENGTH: usize = 6;
/// Usernames are 3 to 20 of `a-z`, `0-9` and `_`, starting with a letter,
/// compared and stored lowercase: see [`validate::normalize_username`].
pub const MIN_USERNAME: usize = 3;
/// See [`MIN_USERNAME`].
pub const MAX_USERNAME: usize = 20;
/// Friends per account. Accepting a request, or sending one to someone who
/// already asked, past this on either side is refused with
/// [`ErrorCode::FriendLimit`].
pub const MAX_FRIENDS: i64 = 1_000;
/// Requests an account has sent that are still unanswered.
pub const MAX_OUTGOING_REQUESTS: i64 = 200;
/// People one account blocks.
pub const MAX_BLOCKS: i64 = 10_000;
/// Characters in a comment.
pub const MAX_COMMENT: usize = 2_000;
/// Characters in [`PublicDecksRequest::search`].
pub const MAX_DECK_SEARCH: usize = 100;
/// Most decks in one [`PublicDecksPage`].
pub const PUBLIC_DECKS_PER_PAGE: usize = 60;
/// Most comments in one [`CommentsPage`].
pub const COMMENTS_PER_PAGE: usize = 50;

/// `deck_cards.board` keys.
pub const BOARDS: &[&str] = &["commander", "companion", "main", "side", "maybe"];
/// `finish` keys, of collection entries, group entries and deck slots.
pub const FINISHES: &[&str] = &["nonfoil", "foil", "etched"];
/// `collection_cards.condition` keys.
pub const CONDITIONS: &[&str] = &["nm", "lp", "mp", "hp", "dmg"];
/// `card_groups.kind` keys.
pub const GROUP_KINDS: &[&str] = &["owned", "wanted"];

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
    /// Someone else has that username.
    UsernameTaken,
    /// Not a username: see [`validate::normalize_username`].
    InvalidUsername,
    /// Pick a username before sending friend requests or commenting.
    UsernameRequired,
    /// You block the person you sent a request to; unblock them first.
    Blocked,
    /// Too many friends, unanswered requests or blocks: [`MAX_FRIENDS`],
    /// [`MAX_OUTGOING_REQUESTS`], [`MAX_BLOCKS`]. The message says which.
    FriendLimit,
    Internal,
    /// A code this version doesn't know.
    #[serde(other)]
    Unknown,
}

impl ErrorCode {
    /// The HTTP status it's sent with.
    pub fn status(self) -> u16 {
        match self {
            ErrorCode::Invalid
            | ErrorCode::InvalidEmail
            | ErrorCode::InvalidCode
            | ErrorCode::InvalidUsername => 400,
            ErrorCode::Unauthorized => 401,
            ErrorCode::AccountFull
            | ErrorCode::UsernameRequired
            | ErrorCode::Blocked
            | ErrorCode::FriendLimit => 403,
            ErrorCode::Resync | ErrorCode::UsernameTaken => 409,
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
    /// A new UUID; the same on every retry.
    pub id: String,
    pub changes: Changes,
}

/// Each deck, group, slot and categorized card appears at most once. The
/// server applies decks before what's in them, and groups before their cards.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Changes {
    pub decks: Vec<DeckChange>,
    pub deck_cards: Vec<DeckCardChange>,
    pub deck_categories: Vec<DeckCategoriesChange>,
    pub collection: Vec<CollectionChange>,
    pub groups: Vec<GroupChange>,
    pub group_cards: Vec<GroupCardChange>,
}

impl Changes {
    pub fn len(&self) -> usize {
        self.decks.len()
            + self.deck_cards.len()
            + self.deck_categories.len()
            + self.collection.len()
            + self.groups.len()
            + self.group_cards.len()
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
    /// The printing whose art was picked for the deck. `Some(None)` (JSON
    /// `null`) clears it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub banner_card_id: Option<Option<String>>,
    /// What part of that art shows, 0 (its top) to [`MAX_BANNER_POSITION`]
    /// (its bottom). `Some(None)` (JSON `null`) goes back to the usual. Sent
    /// whenever the banner is, and the banner with it: it's for that art only.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub banner_position: Option<Option<i64>>,
    /// The Commander bracket picked for the deck, one of [`BRACKETS`].
    /// `Some(None)` (JSON `null`) goes back to none.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub bracket: Option<Option<i64>>,
    /// Whether others can see it. A new deck is private.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<bool>,
    #[serde(default)]
    pub deleted: bool,
    /// Unix ms, by the client's clock. Only used for a new deck.
    pub created_at: i64,
}

/// Tells an absent field (`None`, from `default`) from `null`.
fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::deserialize(d).map(Some)
}

fn nonfoil() -> String {
    FINISHES[0].to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeckCardChange {
    pub deck_id: String,
    pub board: String,
    pub card_id: String,
    /// Absent in a batch that was waiting to be sent when finishes came.
    #[serde(default = "nonfoil")]
    pub finish: String,
    pub oracle_id: String,
    /// The new quantity; 0 removes the card.
    pub quantity: i64,
}

/// What a card is in a deck for, in its owner's words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeckCategoriesChange {
    pub deck_id: String,
    pub oracle_id: String,
    /// All of the card's categories, in no particular order; empty for none.
    /// At most [`MAX_CARD_CATEGORIES`], each of up to [`MAX_CATEGORY_NAME`]
    /// characters.
    pub categories: Vec<String>,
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

/// A new, renamed or deleted group of cards. A new one (an id the server
/// hasn't seen) has a name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupChange {
    pub id: String,
    /// Absent if unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// One of [`GROUP_KINDS`]. Only used for a new group: it never changes.
    pub kind: String,
    #[serde(default)]
    pub deleted: bool,
    /// Unix ms, by the client's clock. Only used for a new group.
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupCardChange {
    pub group_id: String,
    pub card_id: String,
    pub finish: String,
    pub condition: String,
    pub lang: String,
    pub oracle_id: String,
    /// The new quantity; 0 removes the entry.
    pub quantity: i64,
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
    #[serde(default)]
    pub deck_categories: Vec<DeckCategoriesRow>,
    pub collection: Vec<CollectionRow>,
    pub groups: Vec<GroupRow>,
    pub group_cards: Vec<GroupCardRow>,
}

impl SyncResponse {
    /// How many rows it has, of every kind together.
    pub fn rows(&self) -> usize {
        self.decks.len()
            + self.deck_cards.len()
            + self.deck_categories.len()
            + self.collection.len()
            + self.groups.len()
            + self.group_cards.len()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeckRow {
    pub id: String,
    pub name: String,
    pub format: Option<String>,
    pub description: String,
    pub banner_card_id: Option<String>,
    pub banner_position: Option<i64>,
    /// The Commander bracket picked for it, one of [`BRACKETS`].
    #[serde(default)]
    pub bracket: Option<i64>,
    /// Whether others can see it.
    #[serde(default)]
    pub public: bool,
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
    pub finish: String,
    pub oracle_id: String,
    pub quantity: i64,
    /// Unix ms, by the server's clock.
    pub updated_at: i64,
}

/// See [`DeckCategoriesChange`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeckCategoriesRow {
    pub deck_id: String,
    pub oracle_id: String,
    pub categories: Vec<String>,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupRow {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub deleted: bool,
    /// Unix ms.
    pub created_at: i64,
    /// Unix ms, by the server's clock.
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupCardRow {
    pub group_id: String,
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
// Friends

/// Who may read a collection and its groups.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    /// Nobody else. The default.
    #[default]
    Private,
    /// Every friend.
    Friends,
    /// A value this version doesn't know. Never sent by a client.
    #[serde(other)]
    Unknown,
}

/// What others see of an account, and its settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    /// `None` until chosen. Once chosen it can be changed, not removed.
    pub username: Option<String>,
    pub collection_visibility: Visibility,
    /// The printing whose art is the avatar, `None` without one (or from a
    /// server too old to keep it). Only the account itself sees the pictures.
    #[serde(default)]
    pub avatar_card_id: Option<String>,
    /// Likewise for the banner.
    #[serde(default)]
    pub banner_card_id: Option<String>,
}

/// Absent fields are unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileUpdate {
    /// Normalized by the server ([`validate::normalize_username`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection_visibility: Option<Visibility>,
    /// `Some(None)` (JSON `null`) removes it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub avatar_card_id: Option<Option<String>>,
    /// Likewise.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub banner_card_id: Option<Option<String>>,
}

/// Everything about the account's friends, as of now. Lists are sorted by
/// username.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Social {
    pub profile: Profile,
    pub friends: Vec<Friend>,
    /// Requests sent to this account, waiting for its answer.
    pub incoming: Vec<FriendRequest>,
    /// Requests this account sent, waiting for theirs.
    pub outgoing: Vec<FriendRequest>,
    pub blocked: Vec<BlockedPerson>,
    /// How this account's public decks are doing.
    #[serde(default)]
    pub decks: Vec<OwnDeckStats>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Friend {
    /// Their account id.
    pub id: String,
    pub username: String,
    /// Unix ms: when they became friends.
    pub since: i64,
    /// `None` unless they let friends read their collection.
    pub collection: Option<SharedCollection>,
}

/// Where a friend's collection stands, to tell whether a copy of it is up to
/// date without reading it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedCollection {
    /// The version of its last change, or its groups'; 0 if it never had one. A copy read up
    /// to this cursor, in this epoch, is current.
    pub version: i64,
    /// The friend's epoch, as [`FriendCollectionPage::epoch`].
    pub epoch: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FriendRequest {
    /// The other person's account id.
    pub id: String,
    pub username: String,
    /// Unix ms.
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedPerson {
    pub id: String,
    pub username: String,
    /// Unix ms: when they were blocked.
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewFriendRequest {
    /// Normalized by the server ([`validate::normalize_username`]).
    pub username: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FriendRequestSent {
    pub outcome: RequestOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestOutcome {
    /// Waiting for their answer.
    Sent,
    /// They had asked you already: you're friends now.
    Friends,
    /// You were friends already.
    AlreadyFriends,
    /// A value this version doesn't know.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FriendCollectionRequest {
    /// The last version this client has of the friend's collection; 0 for
    /// none, which returns all of it.
    pub cursor: i64,
    /// The [`FriendCollectionPage::epoch`] the cursor is from; none with
    /// cursor 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FriendCollectionPage {
    /// Version of the last row returned, or the request's if there's none.
    pub cursor: i64,
    /// There are rows after `cursor`.
    pub more: bool,
    /// The friend's epoch.
    pub epoch: String,
    /// Entries that changed, in version order; quantity 0 for removed ones.
    pub collection: Vec<CollectionRow>,
    /// Groups that changed, those deleted included.
    pub groups: Vec<GroupRow>,
    /// Entries of groups that changed, as `collection`'s.
    pub group_cards: Vec<GroupCardRow>,
}

// ---------------------------------------------------------------------------
// Public decks

/// What everyone sees of someone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    /// Their account id.
    pub id: String,
    pub username: String,
}

/// What people did with a deck.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeckStats {
    pub views: u64,
    pub likes: u64,
    pub comments: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnDeckStats {
    pub deck_id: String,
    pub stats: DeckStats,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicDeckSort {
    /// Most recently made public first.
    #[default]
    Newest,
    Likes,
    Views,
}

/// Which public decks to list. The account's own are among them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PublicDecksRequest {
    pub sort: PublicDeckSort,
    /// Only those of friends.
    pub friends: bool,
    /// Only those with this in their name, or in their owner's username. At
    /// most [`MAX_DECK_SEARCH`] characters.
    pub search: String,
    /// How many to skip: those listed already.
    pub offset: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicDecksPage {
    pub decks: Vec<PublicDeckSummary>,
    /// There are decks after these.
    pub more: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicDeckSummary {
    pub owner: Person,
    pub id: String,
    pub name: String,
    pub format: Option<String>,
    /// The printing to show it with: its banner, or else a commander, or else
    /// one of its cards. `None` if it's empty.
    pub cover_card_id: Option<String>,
    /// Copies in the deck, commanders included, sideboard and maybeboard not.
    pub cards: u64,
    /// Unix ms: when it was first made public.
    pub published_at: i64,
    pub stats: DeckStats,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicDeck {
    pub owner: Person,
    pub deck: DeckRow,
    /// Without empty slots.
    pub cards: Vec<DeckCardRow>,
    /// Of the cards that have any.
    #[serde(default)]
    pub categories: Vec<DeckCategoriesRow>,
    pub stats: DeckStats,
    /// Whether the reader likes it.
    pub liked: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentsPage {
    /// Newest first.
    pub comments: Vec<Comment>,
    /// What to ask for the comments before these with; `None` if there are
    /// none.
    pub before: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    pub id: String,
    pub author: Person,
    /// Plain text, with line breaks.
    pub text: String,
    /// Unix ms, by the server's clock.
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewComment {
    /// A new UUID; the same on every retry.
    pub id: String,
    /// Tidied by the server ([`validate::comment_text`]).
    pub text: String,
}

// ---------------------------------------------------------------------------
// Export

/// What `GET /v1/export` returns: the account, its devices, and its decks,
/// collection and groups as they are now (without deleted decks and groups,
/// empty slots, or cards without categories).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Export {
    pub account: Account,
    /// Unix ms.
    pub created_at: i64,
    pub devices: Vec<Device>,
    pub decks: Vec<DeckRow>,
    pub deck_cards: Vec<DeckCardRow>,
    #[serde(default)]
    pub deck_categories: Vec<DeckCategoriesRow>,
    pub collection: Vec<CollectionRow>,
    #[serde(default)]
    pub groups: Vec<GroupRow>,
    #[serde(default)]
    pub group_cards: Vec<GroupCardRow>,
    /// Profile, friends, requests, blocks, and how the public decks are
    /// doing. Friends' `collection` is always `None` here.
    #[serde(default)]
    pub social: Social,
    /// What the account wrote on decks, its own included, newest first.
    #[serde(default)]
    pub comments: Vec<WrittenComment>,
    /// Decks the account likes, newest first.
    #[serde(default)]
    pub likes: Vec<GivenLike>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WrittenComment {
    /// The account id of the deck's owner.
    pub owner_id: String,
    pub deck_id: String,
    pub text: String,
    /// Unix ms.
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GivenLike {
    /// The account id of the deck's owner.
    pub owner_id: String,
    pub deck_id: String,
    /// Unix ms.
    pub created_at: i64,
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
            banner_card_id: Some(None),
            banner_position: Some(None),
            bracket: Some(None),
            public: None,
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

    /// What lets the server add something without stopping the sync of the apps
    /// that are out already. Those can't be changed any more, so this has to
    /// stay true.
    #[test]
    fn apps_ignore_what_they_do_not_know() {
        let known = SyncResponse {
            cursor: 7,
            more: false,
            epoch: "e".into(),
            decks: vec![DeckRow {
                id: "d".into(),
                name: "Elves".into(),
                format: None,
                description: String::new(),
                banner_card_id: None,
                banner_position: None,
                bracket: None,
                public: false,
                deleted: false,
                created_at: 1,
                updated_at: 2,
            }],
            deck_cards: vec![DeckCardRow {
                deck_id: "d".into(),
                board: "main".into(),
                card_id: "c".into(),
                finish: "nonfoil".into(),
                oracle_id: "o".into(),
                quantity: 4,
                updated_at: 3,
            }],
            deck_categories: vec![DeckCategoriesRow {
                deck_id: "d".into(),
                oracle_id: "o".into(),
                categories: vec!["Ramp".into()],
                updated_at: 8,
            }],
            collection: vec![CollectionRow {
                card_id: "c".into(),
                finish: "nonfoil".into(),
                condition: "NM".into(),
                lang: "en".into(),
                oracle_id: "o".into(),
                quantity: 2,
                updated_at: 4,
            }],
            groups: vec![GroupRow {
                id: "g".into(),
                name: "Trades".into(),
                kind: "binder".into(),
                deleted: false,
                created_at: 5,
                updated_at: 6,
            }],
            group_cards: vec![GroupCardRow {
                group_id: "g".into(),
                card_id: "c".into(),
                finish: "nonfoil".into(),
                condition: "NM".into(),
                lang: "en".into(),
                oracle_id: "o".into(),
                quantity: 1,
                updated_at: 7,
            }],
        };
        let mut newer = serde_json::to_value(&known).unwrap();
        for list in [
            "decks",
            "deck_cards",
            "deck_categories",
            "collection",
            "groups",
            "group_cards",
        ] {
            let row = &mut newer[list][0];
            assert!(row.is_object(), "no row in {list}");
            row["new_text"] = "new".into();
            row["new_fields"] = serde_json::json!({ "a": [1, null] });
        }
        newer["new_field"] = 1.into();
        newer["new_rows"] = serde_json::json!([{ "id": "n", "deck_id": "d" }]);
        let read: SyncResponse = serde_json::from_value(newer).unwrap();
        assert_eq!(read, known);
    }

    #[test]
    fn unknown_error_codes_are_read() {
        let body: ErrorBody = serde_json::from_str(r#"{"code":"new_one","message":""}"#).unwrap();
        assert_eq!(body.code, ErrorCode::Unknown);
    }
}

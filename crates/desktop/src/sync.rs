//! The user's account: who is signed in, and syncing in the background.
//!
//! [`AccountSync`] decides when to sync and remembers how it went; the title
//! bar button and [`crate::account_dialog`] show that. The blocking work
//! (network, keychain, database) is [`Backend`]'s, off the UI thread.
//!
//! While nobody is signed in this never touches the network, and it never
//! interrupts: problems are a state to look at, not a dialog.
//!
//! Friends ([`crate::friends`]) go through the same session: the [`Server`]
//! has their calls, and [`Backend`] refreshes them and runs their actions. So do
//! public decks, which nothing is kept of here: [`Backend::ask`].

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui_kit::{AppContext as _, BackgroundExecutor, Context, EventEmitter, SharedString, Task};
use scrollrack_core::friends::{self, Refreshed, SocialServer};
use scrollrack_core::sync::account::{self, Conflict, Identity, Link};
use scrollrack_core::sync::protocol::{
    Comment, CommentsPage, DeckStats, Device, ErrorCode, Export, FriendCollectionPage,
    FriendCollectionRequest, NewComment, Profile, ProfileUpdate, PublicDeck, PublicDecksPage,
    PublicDecksRequest, RequestOutcome, Social, SyncRequest, SyncResponse, VerifyResponse,
    Visibility,
};
use scrollrack_core::sync::{
    self, ApiError, Client, CollectionChoice, Db as _, Outcome, SyncLock, TokenStore, Transport,
    client,
};

use crate::catalog::{Guarded, guard};
use crate::updates;
use crate::user_data::{Revision, UserData};

/// Sync this long after the last edit.
const EDIT_DELAY: Duration = Duration::from_secs(3);
/// Sync at least this often while the app is open.
const INTERVAL: Duration = Duration::from_secs(60);
/// The longest wait between tries when syncing keeps failing.
const MAX_BACKOFF: Duration = Duration::from_secs(600);
/// Coming back to the window doesn't sync again this soon after a sync.
const FOCUS_GAP: Duration = Duration::from_secs(5);
/// While syncing fails, edits don't try more often than this.
const FAILING_EDIT_GAP: Duration = Duration::from_secs(15);

// ---------------------------------------------------------------------------
// The server

/// The account server, as the app needs it. [`Client`] is the real one.
pub trait Server: Transport + Send + Sync {
    fn request_code(&self, email: &str) -> Result<(), ApiError>;
    fn verify_code(&self, email: &str, code: &str) -> Result<VerifyResponse, ApiError>;
    fn devices(&self) -> Result<Vec<Device>, ApiError>;
    fn remove_device(&self, id: &str) -> Result<(), ApiError>;
    fn logout(&self) -> Result<(), ApiError>;
    fn delete_account(&self) -> Result<(), ApiError>;
    fn export(&self) -> Result<Export, ApiError>;

    // Friends: see the protocol's docs. `id` is the other person's account.
    fn social(&self) -> Result<Social, ApiError>;
    fn update_profile(&self, update: &ProfileUpdate) -> Result<Profile, ApiError>;
    fn send_friend_request(&self, username: &str) -> Result<RequestOutcome, ApiError>;
    fn accept_friend_request(&self, id: &str) -> Result<(), ApiError>;
    /// Decline theirs, or cancel yours.
    fn delete_friend_request(&self, id: &str) -> Result<(), ApiError>;
    fn remove_friend(&self, id: &str) -> Result<(), ApiError>;
    fn block(&self, id: &str) -> Result<(), ApiError>;
    fn unblock(&self, id: &str) -> Result<(), ApiError>;
    fn friend_collection(
        &self,
        id: &str,
        request: &FriendCollectionRequest,
    ) -> Result<FriendCollectionPage, ApiError>;

    // Public decks, likewise. `owner` is an account, `deck` one of its decks.
    fn public_decks(&self, request: &PublicDecksRequest) -> Result<PublicDecksPage, ApiError>;
    fn public_deck(&self, owner: &str, deck: &str) -> Result<PublicDeck, ApiError>;
    /// Like it, or no longer. What the deck then has.
    fn like_deck(&self, owner: &str, deck: &str, like: bool) -> Result<DeckStats, ApiError>;
    fn deck_comments(
        &self,
        owner: &str,
        deck: &str,
        before: Option<i64>,
    ) -> Result<CommentsPage, ApiError>;
    fn add_deck_comment(
        &self,
        owner: &str,
        deck: &str,
        comment: &NewComment,
    ) -> Result<Comment, ApiError>;
    fn delete_deck_comment(&self, owner: &str, deck: &str, comment: &str) -> Result<(), ApiError>;
}

impl Server for Client {
    fn request_code(&self, email: &str) -> Result<(), ApiError> {
        Client::request_code(self, email)
    }

    fn verify_code(&self, email: &str, code: &str) -> Result<VerifyResponse, ApiError> {
        Client::verify_code(self, email, code, &client::device_name())
    }

    fn devices(&self) -> Result<Vec<Device>, ApiError> {
        Client::devices(self)
    }

    fn remove_device(&self, id: &str) -> Result<(), ApiError> {
        Client::remove_device(self, id)
    }

    fn logout(&self) -> Result<(), ApiError> {
        Client::logout(self)
    }

    fn delete_account(&self) -> Result<(), ApiError> {
        Client::delete_account(self)
    }

    fn export(&self) -> Result<Export, ApiError> {
        Client::export(self)
    }

    fn social(&self) -> Result<Social, ApiError> {
        Client::social(self)
    }

    fn update_profile(&self, update: &ProfileUpdate) -> Result<Profile, ApiError> {
        Client::update_profile(self, update)
    }

    fn send_friend_request(&self, username: &str) -> Result<RequestOutcome, ApiError> {
        Client::send_friend_request(self, username)
    }

    fn accept_friend_request(&self, id: &str) -> Result<(), ApiError> {
        Client::accept_friend_request(self, id)
    }

    fn delete_friend_request(&self, id: &str) -> Result<(), ApiError> {
        Client::delete_friend_request(self, id)
    }

    fn remove_friend(&self, id: &str) -> Result<(), ApiError> {
        Client::remove_friend(self, id)
    }

    fn block(&self, id: &str) -> Result<(), ApiError> {
        Client::block(self, id)
    }

    fn unblock(&self, id: &str) -> Result<(), ApiError> {
        Client::unblock(self, id)
    }

    fn friend_collection(
        &self,
        id: &str,
        request: &FriendCollectionRequest,
    ) -> Result<FriendCollectionPage, ApiError> {
        Client::friend_collection(self, id, request)
    }

    fn public_decks(&self, request: &PublicDecksRequest) -> Result<PublicDecksPage, ApiError> {
        Client::public_decks(self, request)
    }

    fn public_deck(&self, owner: &str, deck: &str) -> Result<PublicDeck, ApiError> {
        Client::public_deck(self, owner, deck)
    }

    fn like_deck(&self, owner: &str, deck: &str, like: bool) -> Result<DeckStats, ApiError> {
        Client::like_deck(self, owner, deck, like)
    }

    fn deck_comments(
        &self,
        owner: &str,
        deck: &str,
        before: Option<i64>,
    ) -> Result<CommentsPage, ApiError> {
        Client::deck_comments(self, owner, deck, before)
    }

    fn add_deck_comment(
        &self,
        owner: &str,
        deck: &str,
        comment: &NewComment,
    ) -> Result<Comment, ApiError> {
        Client::add_deck_comment(self, owner, deck, comment)
    }

    fn delete_deck_comment(&self, owner: &str, deck: &str, comment: &str) -> Result<(), ApiError> {
        Client::delete_deck_comment(self, owner, deck, comment)
    }
}

/// So [`friends::refresh`] can use any [`Server`].
impl SocialServer for dyn Server {
    fn social(&self) -> Result<Social, ApiError> {
        Server::social(self)
    }

    fn friend_collection(
        &self,
        friend_id: &str,
        request: &FriendCollectionRequest,
    ) -> Result<FriendCollectionPage, ApiError> {
        Server::friend_collection(self, friend_id, request)
    }
}

/// Makes the server at an address, with a token to sign in with if there is
/// one.
pub type Connect =
    dyn Fn(&str, Option<&str>) -> Result<Arc<dyn Server>, ApiError> + Send + Sync + 'static;

/// What [`AccountSync`] needs to know from the command line.
pub struct Config {
    /// The server to sign in to. Once signed in, the one in the database is
    /// used.
    pub server: Option<String>,
    pub tokens: TokenStore,
    pub connect: Arc<Connect>,
}

impl Config {
    pub fn new(server: Option<String>, tokens: TokenStore) -> Self {
        Config {
            server,
            tokens,
            connect: Arc::new(|url, token| {
                let client = Client::new(url)?;
                Ok(Arc::new(match token {
                    Some(token) => client.with_token(token),
                    None => client,
                }))
            }),
        }
    }
}

// ---------------------------------------------------------------------------
// Failures

/// Why something didn't work: what it means for syncing, and what to say.
#[derive(Debug, Clone)]
pub struct Failure {
    pub kind: FailureKind,
    pub message: SharedString,
    /// What the server answered, if it did.
    pub code: Option<ErrorCode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// No server to be reached; trying again later may work.
    Offline,
    /// The database isn't signed in (any more): another program using it
    /// signed out.
    SignedOut,
    /// The server doesn't accept this device any more.
    Expired,
    /// This version of the app is too old.
    Outdated,
    /// The system won't hand out the token. Asking again could show the user
    /// another prompt.
    Keychain,
    Other,
}

impl Failure {
    pub(crate) fn new(kind: FailureKind, message: &str) -> Self {
        // Errors are worded to follow "error: "; here they stand alone.
        let mut chars = message.chars();
        let message = chars
            .next()
            .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
            .unwrap_or_default();
        Failure {
            kind,
            message: message.into(),
            code: None,
        }
    }

    fn expired() -> Self {
        Failure::new(
            FailureKind::Expired,
            "this device is signed out; sign in again",
        )
    }
}

impl From<sync::Error> for Failure {
    fn from(e: sync::Error) -> Self {
        let kind = match &e {
            sync::Error::Api(ApiError::Offline(_)) => FailureKind::Offline,
            sync::Error::Api(api) => match api.code() {
                Some(ErrorCode::Unauthorized) => FailureKind::Expired,
                Some(ErrorCode::UpdateRequired) => FailureKind::Outdated,
                _ => FailureKind::Other,
            },
            // The sign-in this was for is over, either way.
            sync::Error::SignedOut | sync::Error::AccountChanged => FailureKind::SignedOut,
            sync::Error::Token(_) => FailureKind::Keychain,
            // Including `Busy`: another program kept the database's lock for
            // longer than a sync waits. Tried again later, like any failure.
            _ => FailureKind::Other,
        };
        let code = match &e {
            sync::Error::Api(api) => api.code(),
            _ => None,
        };
        Failure {
            code,
            ..Failure::new(kind, &e.to_string())
        }
    }
}

impl From<ApiError> for Failure {
    fn from(e: ApiError) -> Self {
        sync::Error::from(e).into()
    }
}

/// Run blocking work, turning a panic into a failure like any other.
fn attempt<T>(work: impl FnOnce() -> Result<T, sync::Error>) -> Result<T, Failure> {
    guard(work).map_err(|e| match e {
        Guarded::Err(e) => e.into(),
        panic => Failure::new(FailureKind::Other, &panic.to_string()),
    })
}

// ---------------------------------------------------------------------------
// The blocking part

/// How much a running sync has sent and received.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Progress {
    pub sent: usize,
    pub received: usize,
}

/// Passes requests on and reports the [`Progress`].
struct Counted<'a> {
    server: &'a dyn Server,
    progress: mpsc::UnboundedSender<Progress>,
    total: Mutex<Progress>,
}

impl Transport for Counted<'_> {
    fn sync(&self, request: &SyncRequest) -> Result<SyncResponse, ApiError> {
        let response = self.server.sync(request)?;
        let mut total = self.total.lock().unwrap_or_else(PoisonError::into_inner);
        total.sent += request.batch.as_ref().map_or(0, |b| b.changes.len());
        total.received += response.rows();
        let _ = self.progress.unbounded_send(*total);
        Ok(response)
    }
}

/// How a sync went.
struct Report {
    /// The signed-in account afterwards.
    link: Option<Link>,
    /// What to reload, also when the sync failed halfway.
    decks_changed: bool,
    collection_changed: bool,
    result: Result<(), Failure>,
}

/// The server with this device's token.
#[derive(Clone)]
struct Session {
    /// The sign-in whose token `server` has.
    identity: Identity,
    server: Arc<dyn Server>,
}

/// Everything slow. Call it off the UI thread.
#[derive(Clone)]
pub struct Backend {
    user: UserData,
    tokens: TokenStore,
    connect: Arc<Connect>,
    /// Kept between syncs: reading the keychain every minute could ask the
    /// user for permission every minute.
    session: Arc<Mutex<Option<Session>>>,
}

impl Backend {
    fn link(&self) -> Result<Option<Link>, Failure> {
        attempt(|| self.user.with(account::current))
    }

    fn session(&self) -> Result<Session, Failure> {
        let link = self
            .link()?
            .ok_or_else(|| Failure::from(sync::Error::SignedOut))?;
        let identity = link.identity();
        let mut session = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(session) = session.as_ref()
            && session.identity == identity
        {
            return Ok(session.clone());
        }
        let Some(token) = attempt(|| Ok(self.tokens.load(&link.token_key)?))? else {
            self.forget(&identity)?;
            return Err(Failure::expired());
        };
        Ok(session
            .insert(Session {
                server: (self.connect)(&link.server_url, Some(&token))?,
                identity,
            })
            .clone())
    }

    /// The database's [`sync::lock`], so no other program syncs, signs in or
    /// out meanwhile. Waits a while for one that does; off the UI thread, as
    /// everything here.
    fn lock(&self) -> Result<SyncLock, Failure> {
        attempt(|| sync::lock(&self.user))
    }

    /// Sign out here, if it's still the sign-in `identity`.
    fn forget(&self, identity: &Identity) -> Result<(), Failure> {
        let _lock = self.lock()?;
        self.unlink(identity)
    }

    /// [`Self::forget`], with the lock held.
    fn unlink(&self, identity: &Identity) -> Result<(), Failure> {
        // Checked and done in one go, in case another program doesn't take
        // the lock.
        attempt(|| self.user.with(|conn| account::unlink_if(conn, identity)))?;
        // A token left behind is useless and not reachable.
        let _ = attempt(|| Ok(self.tokens.delete(&identity.token_key)?));
        Ok(())
    }

    fn sync(&self, progress: mpsc::UnboundedSender<Progress>) -> Report {
        // Filled in by each round merged, also when a later one fails.
        let mut outcome = Outcome::default();
        let result = self.session().and_then(|session| {
            let server = Counted {
                server: &*session.server,
                progress,
                total: Mutex::default(),
            };
            let result =
                attempt(|| sync::sync_as(&self.user, &server, &session.identity, &mut outcome));
            if let Err(e) = &result
                && e.kind == FailureKind::Expired
            {
                self.forget(&session.identity)?;
            }
            result
        });
        Report {
            link: self.link().ok().flatten(),
            decks_changed: outcome.decks_changed,
            collection_changed: outcome.collection_changed,
            result: result.map(drop),
        }
    }

    pub fn request_code(&self, url: &str, email: &str) -> Result<(), Failure> {
        attempt(|| Ok((self.connect)(url, None)?.request_code(email)?))
    }

    /// Trade a code for a token, and see whether signing in needs a decision.
    pub fn verify_code(
        &self,
        url: &str,
        email: &str,
        code: &str,
        executor: BackgroundExecutor,
    ) -> Result<PendingSignIn, Failure> {
        attempt(|| {
            let verified = (self.connect)(url, None)?.verify_code(email, code)?;
            let mut pending = PendingSignIn {
                server: Some((self.connect)(url, Some(&verified.token))?),
                url: url.to_string(),
                verified,
                conflict: None,
                needs_username: false,
                executor,
            };
            pending.conflict = self
                .user
                .with(|conn| account::needs_choice(conn, &pending.verified.account))?;
            // Signing in works without knowing: it's found out after the first
            // sync then.
            pending.needs_username = (pending.server.as_ref())
                .and_then(|server| server.social().ok())
                .is_some_and(|social| social.profile.username.is_none());
            Ok(pending)
        })
    }

    /// Link the database. Returns where its backup is, if it needed one.
    fn finish_sign_in(
        &self,
        mut pending: PendingSignIn,
        choice: CollectionChoice,
    ) -> Result<(Link, Option<PathBuf>), Failure> {
        attempt(|| {
            let client = Client::new(&pending.url)?;
            // The link this made: by now another program may have signed in
            // again, and this token is only for this one.
            let (link, backup) =
                sync::sign_in(&self.user, &self.tokens, &client, &pending.verified, choice)?;
            // From here on the token is the database's.
            let server = pending.server.take();
            *self.session.lock().unwrap_or_else(PoisonError::into_inner) =
                server.map(|server| Session {
                    identity: link.identity(),
                    server,
                });
            Ok((link, backup))
        })
    }

    /// Sign out here at once, then tell the server if it can be reached.
    fn sign_out(&self, link: &Link) -> Result<(), Failure> {
        let identity = link.identity();
        // Only if it's still that sign-in's: another program may have signed
        // in again meanwhile.
        let session = self.session().ok().filter(|s| s.identity == identity);
        self.end(&identity)?;
        if let Some(session) = session {
            let _ = attempt(|| Ok(session.server.logout()?));
        }
        Ok(())
    }

    /// [`Self::forget`], and the kept session with it.
    fn end(&self, identity: &Identity) -> Result<(), Failure> {
        self.forget(identity)?;
        self.drop_session(identity);
        Ok(())
    }

    fn drop_session(&self, identity: &Identity) {
        self.session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take_if(|s| s.identity == *identity);
    }

    /// Delete the account of `link`, the one the user confirmed, on the
    /// server; then sign out here.
    fn delete_account(&self, link: &Link) -> Result<(), Failure> {
        let identity = link.identity();
        let session = self.session()?;
        let lock = self.lock()?;
        // Another program may have signed in again meanwhile, perhaps to
        // another account: that one wasn't confirmed.
        let current = self.link()?.map(|l| l.identity());
        if session.identity != identity || current.as_ref() != Some(&identity) {
            return Err(sync::Error::AccountChanged.into());
        }
        attempt(|| Ok(session.server.delete_account()?))?;
        // The server has already let go of every device.
        self.unlink(&identity)?;
        drop(lock);
        self.drop_session(&identity);
        Ok(())
    }

    /// Save everything the server keeps for the account to `path`, as JSON.
    pub fn export(&self, path: &Path) -> Result<(), Failure> {
        let session = self.session()?;
        let export = attempt(|| Ok(session.server.export()?))?;
        let written = serde_json::to_vec_pretty(&export)
            .map_err(std::io::Error::other)
            .and_then(|json| std::fs::write(path, json));
        written.map_err(|e| {
            let name = path.file_name().unwrap_or(path.as_os_str()).display();
            Failure::new(FailureKind::Other, &format!("couldn't write {name}: {e}"))
        })
    }

    pub fn devices(&self) -> Result<Vec<Device>, Failure> {
        let session = self.session()?;
        attempt(|| Ok(session.server.devices()?))
    }

    pub fn remove_device(&self, id: &str) -> Result<(), Failure> {
        let session = self.session()?;
        attempt(|| Ok(session.server.remove_device(id)?))
    }

    /// The session, if it's still the sign-in `identity`'s: what the user
    /// saw when they asked for something.
    fn session_of(&self, identity: &Identity) -> Result<Session, Failure> {
        let session = self.session()?;
        if session.identity != *identity {
            return Err(sync::Error::AccountChanged.into());
        }
        Ok(session)
    }

    /// Sign out here if the server no longer takes this device's token. If
    /// that fails (another program may have the lock), so does the result:
    /// the sign-in isn't over until it's gone from the database, and the next
    /// sync tries again.
    fn check_expired<T>(
        &self,
        session: &Session,
        result: Result<T, Failure>,
    ) -> Result<T, Failure> {
        if let Err(e) = &result
            && e.kind == FailureKind::Expired
        {
            self.forget(&session.identity)?;
            self.drop_session(&session.identity);
        }
        result
    }

    /// Fetch the friends of the sign-in `identity` and bring the local copies
    /// of their collections up to date.
    pub fn refresh_friends(&self, identity: &Identity) -> Result<Refreshed, Failure> {
        let session = self.session_of(identity)?;
        let result = attempt(|| friends::refresh(&self.user, &&*session.server, &session.identity));
        self.check_expired(&session, result)
    }

    /// Ask the server for something the database has no part in, as the
    /// sign-in `identity`.
    pub fn ask<T>(
        &self,
        identity: &Identity,
        ask: impl FnOnce(&dyn Server) -> Result<T, ApiError>,
    ) -> Result<T, Failure> {
        let session = self.session_of(identity)?;
        let result = attempt(|| Ok(ask(&*session.server)?));
        self.check_expired(&session, result)
    }

    /// Do `action` for the sign-in `identity`. [`Self::refresh_friends`]
    /// shows its effect.
    pub fn friend_action(
        &self,
        identity: &Identity,
        action: &FriendAction,
    ) -> Result<Acted, Failure> {
        let session = self.session_of(identity)?;
        let server = &session.server;
        let result = attempt(|| {
            Ok(match action {
                FriendAction::SetUsername(name) => {
                    let update = ProfileUpdate {
                        username: Some(name.clone()),
                        ..ProfileUpdate::default()
                    };
                    Acted::Profile(server.update_profile(&update)?)
                }
                FriendAction::SetVisibility(visibility) => {
                    let update = ProfileUpdate {
                        collection_visibility: Some(*visibility),
                        ..ProfileUpdate::default()
                    };
                    Acted::Profile(server.update_profile(&update)?)
                }
                FriendAction::SetPicture(picture, card_id) => {
                    let mut update = ProfileUpdate::default();
                    match picture {
                        Picture::Avatar => update.avatar_card_id = Some(card_id.clone()),
                        Picture::Banner => update.banner_card_id = Some(card_id.clone()),
                    }
                    Acted::Profile(server.update_profile(&update)?)
                }
                FriendAction::SendRequest(name) => {
                    Acted::Request(server.send_friend_request(name)?)
                }
                FriendAction::Accept(id) => {
                    server.accept_friend_request(id)?;
                    Acted::Done
                }
                FriendAction::DeleteRequest(id) => {
                    server.delete_friend_request(id)?;
                    Acted::Done
                }
                FriendAction::RemoveFriend(id) => {
                    server.remove_friend(id)?;
                    Acted::Done
                }
                FriendAction::Block(id) => {
                    server.block(id)?;
                    Acted::Done
                }
                FriendAction::Unblock(id) => {
                    server.unblock(id)?;
                    Acted::Done
                }
            })
        });
        let acted = self.check_expired(&session, result)?;
        // A server from before pictures ignores them, without an error.
        if let (FriendAction::SetPicture(picture, card_id), Acted::Profile(profile)) =
            (action, &acted)
            && picture.of(profile) != card_id.as_deref()
        {
            return Err(Failure::new(
                FailureKind::Other,
                "the account server is too old to keep profile pictures",
            ));
        }
        Ok(acted)
    }
}

/// What the server answered to a [`FriendAction`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Acted {
    Done,
    /// The profile after the change.
    Profile(Profile),
    Request(RequestOutcome),
}

/// The pictures of a profile: the art of a card each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picture {
    Avatar,
    Banner,
}

impl Picture {
    /// The printing `profile` uses for it.
    pub fn of(self, profile: &Profile) -> Option<&str> {
        match self {
            Picture::Avatar => profile.avatar_card_id.as_deref(),
            Picture::Banner => profile.banner_card_id.as_deref(),
        }
    }
}

/// Something the user does about friends or their own profile. Ids are the
/// other person's account id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FriendAction {
    /// Already normalized.
    SetUsername(String),
    SetVisibility(Visibility),
    /// To the art of this printing, or to none.
    SetPicture(Picture, Option<String>),
    SendRequest(String),
    Accept(String),
    /// Decline theirs, or cancel yours.
    DeleteRequest(String),
    RemoveFriend(String),
    Block(String),
    Unblock(String),
}

/// A token the server gave out that this database doesn't use yet. Dropping
/// it, wherever that happens, makes the token useless in the background.
pub struct PendingSignIn {
    /// Taken once the database is linked.
    server: Option<Arc<dyn Server>>,
    url: String,
    verified: VerifyResponse,
    /// The user must choose what happens to the two collections.
    pub conflict: Option<Conflict>,
    /// The account has no username yet, as every new one. `false` if the server
    /// didn't say.
    pub needs_username: bool,
    executor: BackgroundExecutor,
}

impl Drop for PendingSignIn {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            self.executor
                .spawn(async move {
                    let _ = attempt(|| Ok(server.logout()?));
                })
                .detach();
        }
    }
}

// ---------------------------------------------------------------------------
// When to sync

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trigger {
    Start,
    Focus,
    Edit,
    Timer,
    /// The user pressed a button.
    User,
}

/// How the last sync went.
#[derive(Debug, Clone)]
pub enum Health {
    Fine,
    Offline,
    /// Tried again later by itself.
    Failing(SharedString),
    /// This version of the app is too old, see [`updates::too_old`]. As with
    /// `Stopped`.
    Outdated,
    /// Only tried again when the user asks.
    Stopped(SharedString),
}

impl Health {
    fn is_stopped(&self) -> bool {
        matches!(self, Health::Outdated | Health::Stopped(_))
    }
}

pub enum AccountEvent {
    /// [`AccountSync::sign_in`] didn't work; the code must be asked again.
    SignInFailed(SharedString),
    /// [`AccountSync::delete_account`] didn't work; still signed in.
    DeleteFailed(SharedString),
    /// A sync went through: a good time to look for news about friends.
    Synced,
}

pub struct AccountSync {
    backend: Backend,
    server: Option<String>,
    /// The signed-in account.
    link: Option<Link>,
    /// The account the server signed this device out of.
    expired: Option<Link>,
    health: Health,
    /// The copy made of the user's data by signing in, this time around.
    backup: Option<PathBuf>,
    /// Set while a sync runs.
    syncing: Option<Progress>,
    /// Run once more when the running sync is done.
    again: bool,
    /// Failed syncs in a row.
    failures: u32,
    last_attempt: Option<Instant>,
    /// Goes up on every sign-in and sign-out, to recognise results from
    /// before.
    epoch: u64,
    /// The token of the sign-in that's being undone.
    leaving: Option<String>,
    /// Set while the account is being deleted.
    deleting: bool,
    /// The last revision whose edits were noticed.
    seen: Revision,
    edit_timer: Option<Task<()>>,
    next_timer: Option<Task<()>>,
}

impl EventEmitter<AccountEvent> for AccountSync {}

impl AccountSync {
    pub fn new(user: UserData, config: Config, cx: &mut Context<Self>) -> Self {
        cx.observe(&Revision::global(cx), |this: &mut Self, revision, cx| {
            let current = *revision.read(cx);
            let edits = |r: Revision| (r.decks, r.collection);
            if edits(current) != edits(this.seen) {
                this.seen = current;
                this.edited(cx);
            }
        })
        .detach();
        let mut this = AccountSync {
            backend: Backend {
                user,
                tokens: config.tokens,
                connect: config.connect,
                session: Arc::default(),
            },
            server: config.server,
            link: None,
            expired: None,
            health: Health::Fine,
            backup: None,
            syncing: None,
            again: false,
            failures: 0,
            last_attempt: None,
            epoch: 0,
            leaving: None,
            deleting: false,
            seen: Revision::current(cx),
            edit_timer: None,
            next_timer: None,
        };
        this.look_up(cx);
        this
    }

    pub fn backend(&self) -> Backend {
        self.backend.clone()
    }

    pub fn link(&self) -> Option<&Link> {
        self.link.as_ref()
    }

    /// The account to sign in to again, after the server signed it out.
    pub fn expired(&self) -> Option<&Link> {
        self.expired.as_ref()
    }

    pub fn health(&self) -> &Health {
        &self.health
    }

    pub fn syncing(&self) -> Option<Progress> {
        self.syncing.filter(|_| self.link.is_some())
    }

    pub fn deleting(&self) -> bool {
        self.deleting
    }

    pub fn backup(&self) -> Option<&PathBuf> {
        self.backup.as_ref()
    }

    /// Where to sign in.
    pub fn server(&self) -> Option<&str> {
        let expired = self.expired.as_ref().map(|l| l.server_url.as_str());
        self.server.as_deref().or(expired)
    }

    /// Whether there's anything to show: an account, or a way to get one.
    pub fn is_available(&self) -> bool {
        self.link.is_some() || self.server().is_some()
    }

    /// See in the database who is signed in, and sync if someone is.
    fn look_up(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let epoch = self.epoch;
        let work = cx.background_spawn(async move { backend.link() });
        cx.spawn(async move |this, cx| {
            let link = work.await;
            let _ = this.update(cx, |this, cx| {
                if epoch == this.epoch
                    && this.link.is_none()
                    && let Ok(Some(link)) = link
                    && this.leaving.as_ref() != Some(&link.token_key)
                {
                    this.signed_in(link);
                    this.request(Trigger::Start, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn signed_in(&mut self, link: Link) {
        self.epoch += 1;
        self.link = Some(link);
        self.expired = None;
        self.health = Health::Fine;
        self.failures = 0;
    }

    /// The window came to the front.
    pub fn focused(&mut self, cx: &mut Context<Self>) {
        if self.link.is_some() {
            self.request(Trigger::Focus, cx);
        } else {
            // `scrollrack login` may have been run meanwhile.
            self.look_up(cx);
        }
    }

    /// The user wants a sync now.
    pub fn sync_now(&mut self, cx: &mut Context<Self>) {
        self.request(Trigger::User, cx);
    }

    /// Decks or collection were edited here.
    fn edited(&mut self, cx: &mut Context<Self>) {
        if self.link.is_none() {
            return;
        }
        let mut delay = EDIT_DELAY;
        if self.failures > 0
            && let Some(last) = self.last_attempt
        {
            let since = cx.background_executor().now().duration_since(last);
            delay = delay.max(FAILING_EDIT_GAP.saturating_sub(since));
        }
        self.edit_timer = Some(Self::request_after(delay, Trigger::Edit, cx));
    }

    fn request_after(delay: Duration, trigger: Trigger, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| this.request(trigger, cx));
        })
    }

    fn request(&mut self, trigger: Trigger, cx: &mut Context<Self>) {
        if self.link.is_none() || (self.health.is_stopped() && trigger != Trigger::User) {
            return;
        }
        if self.syncing.is_some() {
            self.again = true;
            return;
        }
        if trigger == Trigger::Focus
            && let Some(last) = self.last_attempt
            && cx.background_executor().now().duration_since(last) < FOCUS_GAP
        {
            return;
        }
        self.start(cx);
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        // This sync covers whatever they were waiting for.
        self.edit_timer = None;
        self.next_timer = None;
        self.again = false;
        self.syncing = Some(Progress::default());
        self.last_attempt = Some(cx.background_executor().now());
        let (sender, mut progress) = mpsc::unbounded();
        let backend = self.backend.clone();
        let epoch = self.epoch;
        let work = cx.background_spawn(async move { backend.sync(sender) });
        cx.spawn(async move |this, cx| {
            while let Some(progress) = progress.next().await {
                let _ = this.update(cx, |this, cx| {
                    this.syncing = Some(progress);
                    cx.notify();
                });
            }
            let report = work.await;
            let _ = this.update(cx, |this, cx| this.finished(epoch, report, cx));
        })
        .detach();
        cx.notify();
    }

    fn finished(&mut self, epoch: u64, report: Report, cx: &mut Context<Self>) {
        self.syncing = None;
        // Views reload, but this isn't an edit to sync.
        if report.decks_changed {
            self.seen.decks += 1;
            Revision::decks_changed(cx);
        }
        if report.collection_changed {
            self.seen.collection += 1;
            Revision::collection_changed(cx);
        }
        cx.notify();
        if epoch != self.epoch {
            // The user signed out meanwhile, and possibly in again.
            if self.link.is_some() {
                self.start(cx);
            }
            return;
        }
        match report.result {
            Ok(()) => {
                self.link = report.link;
                self.health = Health::Fine;
                self.failures = 0;
                updates::set_too_old(false, cx);
                if self.link.is_some() {
                    cx.emit(AccountEvent::Synced);
                }
            }
            Err(failure) => {
                self.failures += 1;
                self.health = match failure.kind {
                    FailureKind::Offline => Health::Offline,
                    FailureKind::Outdated => {
                        updates::set_too_old(true, cx);
                        Health::Outdated
                    }
                    FailureKind::Keychain => Health::Stopped(failure.message),
                    FailureKind::Expired => {
                        self.expired = self.link.take();
                        Health::Fine
                    }
                    FailureKind::SignedOut => {
                        self.link = None;
                        Health::Fine
                    }
                    FailureKind::Other => Health::Failing(failure.message),
                };
            }
        }
        if self.link.is_none() {
            self.lost(cx);
            return;
        }
        let again = std::mem::take(&mut self.again);
        if self.health.is_stopped() {
            return;
        }
        if again && self.failures == 0 {
            self.start(cx);
            return;
        }
        if again {
            self.edited(cx);
        }
        self.next_timer = Some(Self::request_after(
            retry_delay(self.failures),
            Trigger::Timer,
            cx,
        ));
    }

    /// No longer signed in, found out by a sync or another request.
    fn lost(&mut self, cx: &mut Context<Self>) {
        self.epoch += 1;
        self.edit_timer = None;
        // Another program may have signed in again meanwhile.
        self.look_up(cx);
    }

    /// Something other than a sync (friends) found that the sign-in
    /// `identity` is over: the server signed this device out (and
    /// [`Backend`] signed out here), or another program signed out. As when
    /// a sync finds it.
    pub fn session_lost(&mut self, identity: &Identity, kind: FailureKind, cx: &mut Context<Self>) {
        if self.link.as_ref().map(Link::identity).as_ref() != Some(identity) {
            return;
        }
        match kind {
            FailureKind::Expired => self.expired = self.link.take(),
            FailureKind::SignedOut => self.link = None,
            _ => return,
        }
        self.health = Health::Fine;
        self.next_timer = None;
        self.again = false;
        self.lost(cx);
        cx.notify();
    }

    /// Link the database to the account. Goes on if the dialog is closed.
    pub fn sign_in(
        &mut self,
        pending: PendingSignIn,
        choice: CollectionChoice,
        cx: &mut Context<Self>,
    ) {
        let backend = self.backend.clone();
        let work = cx.background_spawn(async move { backend.finish_sign_in(pending, choice) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok((link, backup)) => {
                        this.signed_in(link);
                        this.backup = backup;
                        if choice == CollectionChoice::UseAccount {
                            // It was emptied, for the account's to come in.
                            this.seen.collection += 1;
                            Revision::collection_changed(cx);
                        }
                        this.request(Trigger::User, cx);
                    }
                    Err(e) => cx.emit(AccountEvent::SignInFailed(e.message)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Decks and collection stay, and signing back in carries on.
    pub fn sign_out(&mut self, cx: &mut Context<Self>) {
        let Some(link) = self.leave(cx) else { return };
        let epoch = self.epoch;
        let backend = self.backend.clone();
        let work = cx.background_spawn({
            let link = link.clone();
            async move { backend.sign_out(&link) }
        });
        cx.spawn(async move |this, cx| {
            let Err(e) = work.await else { return };
            let _ = this.update(cx, |this, cx| {
                // Still signed in, then.
                if epoch == this.epoch {
                    this.leaving = None;
                    this.signed_in(link);
                    this.health = Health::Failing(e.message);
                    // `leave` stopped the timers; syncing carries on.
                    this.next_timer = Some(Self::request_after(INTERVAL, Trigger::Timer, cx));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Stop being signed in here: what signing out and deleting the account
    /// have in common.
    fn leave(&mut self, cx: &mut Context<Self>) -> Option<Link> {
        let link = self.link.take()?;
        self.epoch += 1;
        self.leaving = Some(link.token_key.clone());
        self.backup = None;
        self.edit_timer = None;
        self.next_timer = None;
        self.again = false;
        cx.notify();
        Some(link)
    }

    /// Delete the account on the server, and on success sign out as
    /// [`Self::sign_out`] does. Goes on if the dialog is closed.
    pub fn delete_account(&mut self, cx: &mut Context<Self>) {
        let Some(link) = self.link.clone() else {
            return;
        };
        if self.deleting {
            return;
        }
        self.deleting = true;
        let backend = self.backend.clone();
        let work = cx.background_spawn({
            let link = link.clone();
            async move { backend.delete_account(&link) }
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.deleting = false;
                let ours =
                    |l: &Option<Link>| l.as_ref().is_some_and(|l| l.token_key == link.token_key);
                match result {
                    Ok(()) => {
                        // A sync meanwhile may have found the device signed
                        // out: that was this, not something to report.
                        if ours(&this.expired) {
                            this.expired = None;
                        }
                        if ours(&this.link) {
                            this.leave(cx);
                        }
                    }
                    Err(e) if ours(&this.link) => {
                        // A sync finds out who is signed in now.
                        if matches!(e.kind, FailureKind::Expired | FailureKind::SignedOut) {
                            this.request(Trigger::User, cx);
                        }
                        cx.emit(AccountEvent::DeleteFailed(e.message));
                    }
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

/// When to sync next after `failures` in a row: every minute, then less and
/// less often.
fn retry_delay(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(10);
    (INTERVAL * 2u32.pow(doublings)).min(MAX_BACKOFF)
}

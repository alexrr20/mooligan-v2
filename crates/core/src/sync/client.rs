//! The account server over HTTP. Blocking: call it off the UI thread and
//! without holding the database.

use std::time::Duration;

use scrollrack_protocol::{
    Account, CodeRequest, Comment, CommentsPage, DeckStats, Device, ErrorBody, ErrorCode, Export,
    FriendCollectionPage, FriendCollectionRequest, FriendRequestSent, MAX_DEVICE_NAME, NewComment,
    NewFriendRequest, PROTOCOL_VERSION, Profile, ProfileUpdate, PublicDeck, PublicDecksPage,
    PublicDecksRequest, RequestOutcome, Social, SyncRequest, SyncResponse, VERSION_HEADER,
    VerifyRequest, VerifyResponse,
    validate::{clip, is_uuid},
};
use serde::Serialize;
use serde::de::DeserializeOwned;

use scrollrack_protocol::{MAX_USERNAME, MIN_USERNAME};

use super::Transport;

/// Overrides the server to use, e.g. `http://localhost:8787`.
pub const SERVER_ENV: &str = "SCROLLRACK_SERVER";

/// Largest response read. A full page is about 1.5 MB, more with long deck
/// descriptions.
const MAX_RESPONSE_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// No answer: offline, or the server is down. Trying later may work.
    #[error("can't reach the server: {0}")]
    Offline(String),
    /// The server said no.
    #[error("{}", describe(.0))]
    Server(ErrorBody),
    #[error("unexpected answer from the server: {0}")]
    BadResponse(String),
    #[error("{0} isn't a usable server address: it must start with https://")]
    BadServerUrl(String),
}

impl ApiError {
    pub fn code(&self) -> Option<ErrorCode> {
        match self {
            ApiError::Server(body) => Some(body.code),
            _ => None,
        }
    }
}

/// Worded for users.
fn describe(body: &ErrorBody) -> String {
    match body.code {
        ErrorCode::InvalidEmail => "that email address doesn't look right".into(),
        ErrorCode::InvalidCode => "that code is wrong or has expired".into(),
        ErrorCode::Unauthorized => "this device is signed out; sign in again".into(),
        ErrorCode::RateLimited => "too many attempts; wait a while and try again".into(),
        ErrorCode::UpdateRequired => {
            "this version of Scroll Rack is too old to sync; please update".into()
        }
        ErrorCode::EmailFailed => "the email couldn't be sent; try again later".into(),
        ErrorCode::Resync => "the server was restored from a backup; sync again".into(),
        ErrorCode::AccountFull => {
            // The server says which limit, e.g. "the account is full: too many
            // decks". What makes room depends on it, so no advice here.
            format!("{}; these changes weren't synced", body.message)
        }
        ErrorCode::UsernameTaken => "that username is taken".into(),
        ErrorCode::InvalidUsername => format!(
            "usernames are {MIN_USERNAME} to {MAX_USERNAME} letters, digits or _, starting \
             with a letter"
        ),
        ErrorCode::UsernameRequired => "pick a username first".into(),
        ErrorCode::Blocked => "you have blocked them; unblock them first".into(),
        // The server says which limit.
        ErrorCode::FriendLimit => body.message.clone(),
        ErrorCode::Internal => "the server had a problem; try again later".into(),
        ErrorCode::NotFound => format!("not found: {}", body.message),
        ErrorCode::Invalid | ErrorCode::Unknown => {
            format!("the server refused: {}", body.message)
        }
    }
}

/// The server to sign in to: [`SERVER_ENV`], else the one this build was made
/// for (the same variable at compile time), else none.
pub fn default_server() -> Option<String> {
    std::env::var(SERVER_ENV)
        .ok()
        .or_else(|| option_env!("SCROLLRACK_SERVER").map(Into::into))
        .filter(|s| !s.trim().is_empty())
}

/// This computer's name, for the device list.
pub fn device_name() -> String {
    let host = gethostname::gethostname().to_string_lossy().into_owned();
    let name = host.strip_suffix(".local").unwrap_or(&host).trim();
    if name.is_empty() {
        "Unnamed device".into()
    } else {
        clip(name, MAX_DEVICE_NAME)
    }
}

#[derive(Clone)]
pub struct Client {
    agent: ureq::Agent,
    /// Without a trailing slash.
    url: String,
    token: Option<String>,
}

impl Client {
    /// `url` must be https, except for this computer itself.
    pub fn new(url: &str) -> Result<Client, ApiError> {
        let url = url.trim().trim_end_matches('/').to_string();
        if !is_safe(&url) {
            return Err(ApiError::BadServerUrl(url));
        }
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            // The token must not follow a redirect somewhere else.
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(Duration::from_secs(120)))
            .build()
            .into();
        Ok(Client {
            agent,
            url,
            token: None,
        })
    }

    pub fn with_token(mut self, token: impl Into<String>) -> Client {
        self.token = Some(token.into());
        self
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// Email a sign-in code. Succeeds whether or not there's an account yet;
    /// the first sign-in creates it.
    pub fn request_code(&self, email: &str) -> Result<(), ApiError> {
        let email = email.trim().to_string();
        self.post("/v1/auth/code", &CodeRequest { email })
            .and_then(check)
            .map(drop)
    }

    /// Trade the emailed code for a token.
    pub fn verify_code(
        &self,
        email: &str,
        code: &str,
        device_name: &str,
    ) -> Result<VerifyResponse, ApiError> {
        let request = VerifyRequest {
            email: email.trim().to_string(),
            code: code.chars().filter(|c| !c.is_whitespace()).collect(),
            device_name: device_name.to_string(),
        };
        json(self.post("/v1/auth/verify", &request)?)
    }

    pub fn account(&self) -> Result<Account, ApiError> {
        json(self.get("/v1/account")?)
    }

    pub fn devices(&self) -> Result<Vec<Device>, ApiError> {
        json(self.get("/v1/devices")?)
    }

    /// Sign a device out.
    pub fn remove_device(&self, id: &str) -> Result<(), ApiError> {
        if !is_uuid(id) {
            return Err(ApiError::BadResponse(format!("bad device id {id}")));
        }
        let request = self.agent.delete(format!("{}/v1/devices/{id}", self.url));
        check(self.headers(request).call().map_err(offline)?).map(drop)
    }

    /// Delete the account and everything the server keeps for it. Every
    /// device is signed out.
    pub fn delete_account(&self) -> Result<(), ApiError> {
        let request = self.agent.delete(format!("{}/v1/account", self.url));
        check(self.headers(request).call().map_err(offline)?).map(drop)
    }

    /// Everything the server keeps for the account.
    pub fn export(&self) -> Result<Export, ApiError> {
        json(self.get("/v1/export")?)
    }

    /// Make the token useless.
    pub fn logout(&self) -> Result<(), ApiError> {
        let request = self.agent.post(format!("{}/v1/auth/logout", self.url));
        check(self.headers(request).send_empty().map_err(offline)?).map(drop)
    }

    // -- Friends (see the protocol's docs) --------------------------------

    /// Profile, friends, requests and blocks, as of now.
    pub fn social(&self) -> Result<Social, ApiError> {
        json(self.get("/v1/social")?)
    }

    pub fn update_profile(&self, update: &ProfileUpdate) -> Result<Profile, ApiError> {
        let request = self.agent.put(format!("{}/v1/profile", self.url));
        json(self.headers(request).send_json(update).map_err(offline)?)
    }

    pub fn send_friend_request(&self, username: &str) -> Result<RequestOutcome, ApiError> {
        let request = NewFriendRequest {
            username: username.trim().to_string(),
        };
        let sent: FriendRequestSent = json(self.post("/v1/friends/requests", &request)?)?;
        Ok(sent.outcome)
    }

    /// Accept the request from the account `id`.
    pub fn accept_friend_request(&self, id: &str) -> Result<(), ApiError> {
        let path = format!("/v1/friends/requests/{}/accept", person(id)?);
        let request = self.agent.post(format!("{}{path}", self.url));
        check(self.headers(request).send_empty().map_err(offline)?).map(drop)
    }

    /// Decline the request from the account `id`, or cancel the one sent to
    /// it.
    pub fn delete_friend_request(&self, id: &str) -> Result<(), ApiError> {
        self.delete(&format!("/v1/friends/requests/{}", person(id)?))
    }

    pub fn remove_friend(&self, id: &str) -> Result<(), ApiError> {
        self.delete(&format!("/v1/friends/{}", person(id)?))
    }

    pub fn block(&self, id: &str) -> Result<(), ApiError> {
        let request = (self.agent).put(format!("{}/v1/blocks/{}", self.url, person(id)?));
        check(self.headers(request).send_empty().map_err(offline)?).map(drop)
    }

    pub fn unblock(&self, id: &str) -> Result<(), ApiError> {
        self.delete(&format!("/v1/blocks/{}", person(id)?))
    }

    /// One page of the friend `id`'s collection.
    pub fn friend_collection(
        &self,
        id: &str,
        request: &FriendCollectionRequest,
    ) -> Result<FriendCollectionPage, ApiError> {
        json(self.post(&format!("/v1/friends/{}/collection", person(id)?), request)?)
    }

    // -- Public decks (see the protocol's docs) -----------------------------

    pub fn public_decks(&self, request: &PublicDecksRequest) -> Result<PublicDecksPage, ApiError> {
        json(self.post("/v1/decks/public", request)?)
    }

    /// The deck `deck` of the account `owner`. Counts as a view.
    pub fn public_deck(&self, owner: &str, deck: &str) -> Result<PublicDeck, ApiError> {
        json(self.get(&deck_path(owner, deck)?)?)
    }

    /// Like a deck, or take the like back.
    pub fn like_deck(&self, owner: &str, deck: &str, like: bool) -> Result<DeckStats, ApiError> {
        let url = format!("{}{}/like", self.url, deck_path(owner, deck)?);
        json(if like {
            let request = self.agent.put(url);
            self.headers(request).send_empty().map_err(offline)?
        } else {
            let request = self.agent.delete(url);
            self.headers(request).call().map_err(offline)?
        })
    }

    /// A deck's newest comments, or those before [`CommentsPage::before`].
    pub fn deck_comments(
        &self,
        owner: &str,
        deck: &str,
        before: Option<i64>,
    ) -> Result<CommentsPage, ApiError> {
        let mut path = format!("{}/comments", deck_path(owner, deck)?);
        if let Some(before) = before {
            path.push_str(&format!("?before={before}"));
        }
        json(self.get(&path)?)
    }

    pub fn add_deck_comment(
        &self,
        owner: &str,
        deck: &str,
        comment: &NewComment,
    ) -> Result<Comment, ApiError> {
        json(self.post(&format!("{}/comments", deck_path(owner, deck)?), comment)?)
    }

    pub fn delete_deck_comment(
        &self,
        owner: &str,
        deck: &str,
        comment: &str,
    ) -> Result<(), ApiError> {
        if !is_uuid(comment) {
            return Err(ApiError::BadResponse(format!("bad comment id {comment}")));
        }
        self.delete(&format!("{}/comments/{comment}", deck_path(owner, deck)?))
    }

    fn delete(&self, path: &str) -> Result<(), ApiError> {
        let request = self.agent.delete(format!("{}{path}", self.url));
        check(self.headers(request).call().map_err(offline)?).map(drop)
    }

    fn get(&self, path: &str) -> Result<Response, ApiError> {
        let request = self.agent.get(format!("{}{path}", self.url));
        self.headers(request).call().map_err(offline)
    }

    fn post(&self, path: &str, body: &impl Serialize) -> Result<Response, ApiError> {
        let request = self.agent.post(format!("{}{path}", self.url));
        self.headers(request).send_json(body).map_err(offline)
    }

    fn headers<B>(&self, request: ureq::RequestBuilder<B>) -> ureq::RequestBuilder<B> {
        let request = request
            .header(
                "User-Agent",
                concat!("ScrollRack/", env!("CARGO_PKG_VERSION")),
            )
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string());
        match &self.token {
            Some(token) => request.header("Authorization", format!("Bearer {token}")),
            None => request,
        }
    }
}

impl Transport for Client {
    fn sync(&self, request: &SyncRequest) -> Result<SyncResponse, ApiError> {
        json(self.post("/v1/sync", request)?)
    }
}

type Response = ureq::http::Response<ureq::Body>;

/// An account id, safe in a path.
fn person(id: &str) -> Result<&str, ApiError> {
    if is_uuid(id) {
        Ok(id)
    } else {
        Err(ApiError::BadResponse(format!("bad account id {id}")))
    }
}

fn deck_path(owner: &str, deck: &str) -> Result<String, ApiError> {
    if !is_uuid(deck) {
        return Err(ApiError::BadResponse(format!("bad deck id {deck}")));
    }
    Ok(format!("/v1/people/{}/decks/{deck}", person(owner)?))
}

fn offline(e: ureq::Error) -> ApiError {
    ApiError::Offline(e.to_string())
}

/// Turn a failure status into the error in its body.
fn check(mut response: Response) -> Result<Response, ApiError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    match response.body_mut().read_json::<ErrorBody>() {
        Ok(body) => Err(ApiError::Server(body)),
        // Not from our server: a proxy in front of one that's down, most
        // likely.
        Err(_) if status.is_server_error() => Err(ApiError::Offline(format!("HTTP {status}"))),
        Err(_) => Err(ApiError::BadResponse(format!("HTTP {status}"))),
    }
}

fn json<T: DeserializeOwned>(response: Response) -> Result<T, ApiError> {
    check(response)?
        .body_mut()
        .with_config()
        .limit(MAX_RESPONSE_BYTES)
        .read_json()
        .map_err(|e| match e {
            ureq::Error::Json(_) => ApiError::BadResponse(e.to_string()),
            // The connection broke halfway.
            e => offline(e),
        })
}

/// https, or plain http to this computer (a development server).
fn is_safe(url: &str) -> bool {
    let Ok(uri) = url.parse::<ureq::http::Uri>() else {
        return false;
    };
    match (uri.scheme_str(), uri.host()) {
        (Some("https"), Some(_)) => true,
        (Some("http"), Some(host)) => matches!(host, "localhost" | "127.0.0.1" | "[::1]"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_or_this_computer() {
        for ok in [
            "https://sync.example.com",
            "https://sync.example.com/",
            "http://localhost:8787",
            "http://127.0.0.1:8787",
        ] {
            assert!(Client::new(ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://sync.example.com",
            "http://localhost.example.com",
            "http://localhost@example.com",
            "sync.example.com",
            "ftp://localhost",
            "",
        ] {
            assert!(Client::new(bad).is_err(), "{bad}");
        }
    }
}

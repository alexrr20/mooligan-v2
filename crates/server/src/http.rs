//! Routes, and what they have in common: the version check, sign-in, and
//! errors that are always an `ErrorBody`.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use axum::extract::rejection::JsonRejection;
use axum::extract::{
    ConnectInfo, DefaultBodyLimit, FromRequest, FromRequestParts, MatchedPath, Path, RawQuery,
    Request, State,
};
use axum::http::header::{AUTHORIZATION, CONTENT_LENGTH};
use axum::http::request::Parts;
use axum::http::{HeaderName, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Extension, Json, Router};
use http_body_util::{BodyExt, Limited};
use scrollrack_protocol::{
    Account, CodeRequest, Comment, CommentsPage, DeckStats, Device, ErrorCode, Export,
    FriendCollectionPage, FriendCollectionRequest, FriendRequestSent, MAX_BODY_BYTES,
    MIN_PROTOCOL_VERSION, NewComment, NewFriendRequest, PROTOCOL_VERSION, Profile, ProfileUpdate,
    PublicDeck, PublicDecksPage, PublicDecksRequest, Social, SyncRequest, SyncResponse,
    VERSION_HEADER, VerifyRequest, VerifyResponse,
};
use serde::de::DeserializeOwned;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::compression::CompressionLayer;
use uuid::Uuid;

use crate::auth::{self, Session};
use crate::error::{ApiError, ApiResult};
use crate::{App, decks, export, friends, sync};

/// Plenty for an email address, a code and a device name. These requests come
/// from anyone.
const MAX_AUTH_BODY_BYTES: usize = 16 * 1024;

pub fn router(app: App) -> Router {
    let sign_in = Router::new()
        .route("/v1/auth/code", post(request_code))
        .route("/v1/auth/verify", post(verify))
        .layer(middleware::from_fn(refuse_large::<MAX_AUTH_BODY_BYTES>))
        .layer(DefaultBodyLimit::max(MAX_AUTH_BODY_BYTES));
    let signed_in = Router::new()
        .route("/v1/auth/logout", post(logout))
        .route("/v1/account", get(account).delete(delete_account))
        .route("/v1/export", get(export))
        .route("/v1/devices", get(devices))
        .route("/v1/devices/{id}", delete(remove_device))
        .route("/v1/sync", post(sync_rows))
        .route("/v1/social", get(social))
        .route("/v1/profile", put(update_profile))
        .route("/v1/friends/requests", post(send_friend_request))
        .route("/v1/friends/requests/{id}", delete(delete_friend_request))
        .route(
            "/v1/friends/requests/{id}/accept",
            post(accept_friend_request),
        )
        .route("/v1/friends/{id}", delete(remove_friend))
        .route("/v1/friends/{id}/collection", post(friend_collection))
        .route("/v1/blocks/{id}", put(block).delete(unblock))
        .route("/v1/decks/public", post(public_decks))
        .route("/v1/people/{id}/decks/{deck}", get(public_deck))
        .route(
            "/v1/people/{id}/decks/{deck}/like",
            put(like_deck).delete(unlike_deck),
        )
        .route(
            "/v1/people/{id}/decks/{deck}/comments",
            get(comments).post(comment),
        )
        .route(
            "/v1/people/{id}/decks/{deck}/comments/{comment}",
            delete(delete_comment),
        )
        .route_layer(middleware::from_fn_with_state(app.clone(), require_session))
        .layer(middleware::from_fn(refuse_large::<MAX_BODY_BYTES>))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES));
    let all = sign_in
        .merge(signed_in)
        .route_layer(middleware::from_fn(check_version))
        .route("/health", get(health));
    with_errors(all).with_state(app)
}

/// Errors that no handler makes, and what goes around everything.
fn with_errors<S: Clone + Send + Sync + 'static>(router: Router<S>) -> Router<S> {
    router
        .fallback(async || ApiError::new(ErrorCode::NotFound, "no such page"))
        .method_not_allowed_fallback(async || ApiError::new(ErrorCode::NotFound, "no such method"))
        .layer(CatchPanicLayer::custom(|_| {
            // The panic hook has logged it.
            ApiError::internal("a request panicked").into_response()
        }))
        .layer(CompressionLayer::new())
        .layer(middleware::from_fn(log))
}

async fn health(State(app): State<App>) -> ApiResult<&'static str> {
    sqlx::query("SELECT 1").execute(&app.db).await?;
    Ok("ok")
}

async fn request_code(
    State(app): State<App>,
    ClientIp(ip): ClientIp,
    Body(request): Body<CodeRequest>,
) -> ApiResult<StatusCode> {
    auth::request_code(&app, &request.email, ip).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn verify(
    State(app): State<App>,
    ClientIp(ip): ClientIp,
    Body(request): Body<VerifyRequest>,
) -> ApiResult<Json<VerifyResponse>> {
    Ok(Json(auth::verify(&app, &request, ip).await?))
}

async fn logout(
    State(app): State<App>,
    Extension(session): Extension<Session>,
) -> ApiResult<StatusCode> {
    auth::remove_device(&app, session.user_id, session.id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn account(
    State(app): State<App>,
    Extension(session): Extension<Session>,
) -> ApiResult<Json<Account>> {
    let mut db = app.db.acquire().await?;
    let account = auth::account(&mut db, session.user_id, &session.email).await?;
    Ok(Json(account))
}

async fn delete_account(
    State(app): State<App>,
    Extension(session): Extension<Session>,
) -> ApiResult<StatusCode> {
    auth::delete_account(&app, &session).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn export(
    State(app): State<App>,
    Extension(session): Extension<Session>,
) -> ApiResult<Json<Export>> {
    Ok(Json(export::export(&app, &session).await?))
}

async fn devices(
    State(app): State<App>,
    Extension(session): Extension<Session>,
) -> ApiResult<Json<Vec<Device>>> {
    Ok(Json(auth::devices(&app, &session).await?))
}

async fn remove_device(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    // Someone else's device and none at all look the same.
    let removed = match Uuid::try_parse(&id) {
        Ok(id) => auth::remove_device(&app, session.user_id, id).await?,
        Err(_) => false,
    };
    if !removed {
        return Err(ApiError::new(ErrorCode::NotFound, "no such device"));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn sync_rows(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    Body(request): Body<SyncRequest>,
) -> ApiResult<Json<SyncResponse>> {
    let page = sync::sync(&app.db, session.user_id, &request, app.page_rows).await?;
    Ok(Json(page))
}

async fn social(
    State(app): State<App>,
    Extension(session): Extension<Session>,
) -> ApiResult<Json<Social>> {
    Ok(Json(friends::social(&app, session.user_id).await?))
}

async fn update_profile(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    Body(update): Body<ProfileUpdate>,
) -> ApiResult<Json<Profile>> {
    let profile = friends::update_profile(&app, session.user_id, &update).await?;
    Ok(Json(profile))
}

async fn send_friend_request(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    Body(request): Body<NewFriendRequest>,
) -> ApiResult<Json<FriendRequestSent>> {
    let outcome = friends::send_request(&app, session.user_id, &request.username).await?;
    Ok(Json(FriendRequestSent { outcome }))
}

async fn accept_friend_request(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    friends::accept_request(&app, session.user_id, person(&id)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_friend_request(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    friends::delete_requests(&app, session.user_id, person(&id)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_friend(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    friends::remove_friend(&app, session.user_id, person(&id)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn friend_collection(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    Path(id): Path<String>,
    Body(request): Body<FriendCollectionRequest>,
) -> ApiResult<Json<FriendCollectionPage>> {
    // Like any collection that can't be read.
    let friend = Uuid::try_parse(&id).map_err(|_| friends::not_shared())?;
    let page = friends::collection(&app, session.user_id, friend, &request).await?;
    Ok(Json(page))
}

async fn block(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    friends::block(&app, session.user_id, person(&id)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn unblock(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    friends::unblock(&app, session.user_id, person(&id)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn public_decks(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    Body(request): Body<PublicDecksRequest>,
) -> ApiResult<Json<PublicDecksPage>> {
    let page = decks::list(&app, session.user_id, &request).await?;
    Ok(Json(page))
}

async fn public_deck(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    Path((owner, deck)): Path<(String, String)>,
) -> ApiResult<Json<PublicDeck>> {
    let deck = decks::read(&app, session.user_id, deck_key(&owner, &deck)?).await?;
    Ok(Json(deck))
}

async fn like_deck(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    Path((owner, deck)): Path<(String, String)>,
) -> ApiResult<Json<DeckStats>> {
    let stats = decks::like(&app, session.user_id, deck_key(&owner, &deck)?).await?;
    Ok(Json(stats))
}

async fn unlike_deck(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    Path((owner, deck)): Path<(String, String)>,
) -> ApiResult<Json<DeckStats>> {
    let stats = decks::unlike(&app, session.user_id, deck_key(&owner, &deck)?).await?;
    Ok(Json(stats))
}

async fn comments(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    Path((owner, deck)): Path<(String, String)>,
    RawQuery(query): RawQuery,
) -> ApiResult<Json<CommentsPage>> {
    let before = match query.as_deref() {
        None | Some("") => None,
        Some(query) => Some(
            (query.strip_prefix("before="))
                .and_then(|n| n.parse().ok())
                .ok_or_else(|| ApiError::new(ErrorCode::Invalid, "bad query"))?,
        ),
    };
    let key = deck_key(&owner, &deck)?;
    let page = decks::comments(&app, session.user_id, key, before).await?;
    Ok(Json(page))
}

async fn comment(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    Path((owner, deck)): Path<(String, String)>,
    Body(comment): Body<NewComment>,
) -> ApiResult<Json<Comment>> {
    let key = deck_key(&owner, &deck)?;
    let comment = decks::comment(&app, session.user_id, key, &comment).await?;
    Ok(Json(comment))
}

async fn delete_comment(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    Path((owner, deck, comment)): Path<(String, String, String)>,
) -> ApiResult<StatusCode> {
    let key = deck_key(&owner, &deck)?;
    // One that can't be any is as good as gone.
    if let Ok(comment) = Uuid::try_parse(&comment) {
        decks::delete_comment(&app, session.user_id, key, comment).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The deck in a path. One that can't be any is like one that's private.
fn deck_key(owner: &str, deck: &str) -> ApiResult<decks::Key> {
    match (Uuid::try_parse(owner), Uuid::try_parse(deck)) {
        (Ok(owner), Ok(deck)) => Ok(decks::Key { owner, deck }),
        _ => Err(decks::no_such_deck()),
    }
}

/// The account id in a path. One that can't be any is like one nobody has.
fn person(id: &str) -> ApiResult<Uuid> {
    Uuid::try_parse(id).map_err(|_| friends::no_such_account())
}

/// Lets only signed-in devices through, as a [`Session`] for the handler.
async fn require_session(
    State(app): State<App>,
    mut request: Request,
    next: Next,
) -> ApiResult<Response> {
    let token = (request.headers().get(AUTHORIZATION))
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    let session = match token {
        Some(token) => auth::session(&app, token).await?,
        None => None,
    };
    let Some(session) = session else {
        skip_body(request).await;
        return Err(ApiError::new(ErrorCode::Unauthorized, "not signed in"));
    };
    request.extensions_mut().insert(session);
    Ok(next.run(request).await)
}

/// Let a refused client finish sending. If we answered and hung up halfway,
/// it would see a broken connection instead of the reason, and take it for
/// being offline. Keeps nothing in memory.
async fn skip_body(request: Request) {
    let skip = async {
        // Some more than is allowed, for bodies refused for their size.
        let mut body = Limited::new(request.into_body(), 2 * MAX_BODY_BYTES);
        while let Some(Ok(_)) = body.frame().await {}
    };
    let _ = tokio::time::timeout(Duration::from_secs(20), skip).await;
}

/// Refuse a body that says it's larger than `MAX`, but let it arrive (see
/// [`skip_body`]). One that doesn't say is cut off by the `DefaultBodyLimit`.
async fn refuse_large<const MAX: usize>(request: Request, next: Next) -> Response {
    let length = (request.headers().get(CONTENT_LENGTH))
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok());
    if length.is_some_and(|n| n > MAX) {
        skip_body(request).await;
        return ApiError::new(ErrorCode::Invalid, "the request is too large").into_response();
    }
    next.run(request).await
}

/// The [`VERSION_HEADER`], if it's a number.
fn protocol_version(request: &Request) -> Option<u32> {
    let version = request.headers().get(VERSION_HEADER)?;
    version.to_str().ok()?.parse().ok()
}

/// Lets in the versions this server can serve. Not newer ones: it would drop
/// what it doesn't know of them, as if it were saved.
async fn check_version(request: Request, next: Next) -> Response {
    let spoken = MIN_PROTOCOL_VERSION..=PROTOCOL_VERSION;
    if protocol_version(&request).is_some_and(|v| spoken.contains(&v)) {
        next.run(request).await
    } else {
        skip_body(request).await;
        let message = format!(
            "this server speaks protocol versions {MIN_PROTOCOL_VERSION} to {PROTOCOL_VERSION}"
        );
        ApiError::new(ErrorCode::UpdateRequired, message).into_response()
    }
}

/// One line per request, with the route rather than the path: nothing in it
/// points to a person. The protocol version tells when nobody uses an old one
/// any more.
async fn log(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let route = request.extensions().get::<MatchedPath>().cloned();
    let route = route.as_ref().map_or("(none)", MatchedPath::as_str);
    let version = protocol_version(&request).map_or("-".to_string(), |v| v.to_string());
    let started = Instant::now();
    let response = next.run(request).await;
    let (status, ms) = (response.status().as_u16(), started.elapsed().as_millis());
    if route == "/health" {
        tracing::debug!("{method} {route} {status} {ms} ms");
    } else {
        tracing::info!("{method} {route} {status} {ms} ms, protocol {version}");
    }
    response
}

struct ClientIp(IpAddr);

impl FromRequestParts<App> for ClientIp {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> ApiResult<ClientIp> {
        if app.log_forwarding {
            log_forwarding(parts);
        }
        if let Some(name) = &app.client_ip_header {
            match client_ip(parts, name, app.client_ip_hops) {
                Some(ip) => return Ok(ClientIp(ip)),
                None => tracing::warn!("no client address in the {name} header"),
            }
        }
        match parts.extensions.get::<ConnectInfo<SocketAddr>>() {
            Some(ConnectInfo(addr)) => Ok(ClientIp(addr.ip())),
            None => Err(ApiError::internal("no client address")),
        }
    }
}

/// The address `hops` entries from the end of the header's list, all its
/// lines taken together. Each proxy adds the address it sees at the end;
/// anything further left may come from the client.
fn client_ip(parts: &Parts, name: &HeaderName, hops: usize) -> Option<IpAddr> {
    let mut entries = Vec::new();
    for line in parts.headers.get_all(name) {
        entries.extend(line.to_str().ok()?.split(',').map(str::trim));
    }
    let entry = entries.len().checked_sub(hops).map(|i| entries[i])?;
    entry.parse().ok().or_else(|| {
        // With a port: `1.2.3.4:5678` or `[2001:db8::1]:5678`.
        entry.parse::<SocketAddr>().ok().map(|a| a.ip())
    })
}

/// See [`crate::Config::log_forwarding`].
fn log_forwarding(parts: &Parts) {
    let headers = [
        "x-forwarded-for",
        "x-real-ip",
        "true-client-ip",
        "cf-connecting-ip",
        "forwarded",
    ]
    .iter()
    .map(|name| {
        let values: Vec<_> = (parts.headers.get_all(*name).iter())
            .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
            .collect();
        format!("{name}: {values:?}")
    })
    .collect::<Vec<_>>();
    let peer = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(a)| a.ip());
    tracing::info!("forwarding headers: {}; peer: {peer:?}", headers.join("; "));
}

/// `Json`, with an [`ApiError`] when it isn't.
struct Body<T>(T);

impl<T: DeserializeOwned> FromRequest<App> for Body<T> {
    type Rejection = ApiError;

    async fn from_request(request: Request, app: &App) -> ApiResult<Body<T>> {
        Json::from_request(request, app)
            .await
            .map(|Json(body)| Body(body))
            .map_err(|e: JsonRejection| ApiError::new(ErrorCode::Invalid, e.body_text()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scrollrack_protocol::ErrorBody;

    #[test]
    fn the_client_is_counted_from_the_end() {
        let ip = |lines: &[&str], hops| {
            let mut request = Request::builder();
            for line in lines {
                request = request.header("x-forwarded-for", *line);
            }
            let (parts, ()) = request.body(()).unwrap().into_parts();
            let name = HeaderName::from_static("x-forwarded-for");
            client_ip(&parts, &name, hops).map(|ip| ip.to_string())
        };
        let spoofed = ["6.6.6.6, 1.2.3.4"];
        assert_eq!(ip(&spoofed, 1).as_deref(), Some("1.2.3.4"));
        assert_eq!(ip(&spoofed, 2).as_deref(), Some("6.6.6.6"));
        assert_eq!(ip(&spoofed, 3), None);
        assert_eq!(ip(&["6.6.6.6", "1.2.3.4"], 1).as_deref(), Some("1.2.3.4"));
        assert_eq!(ip(&["1.2.3.4:99"], 1).as_deref(), Some("1.2.3.4"));
        assert_eq!(ip(&["[2001:db8::1]:99"], 1).as_deref(), Some("2001:db8::1"));
        assert_eq!(ip(&["junk"], 1), None);
        assert_eq!(ip(&[], 1), None);
    }

    #[tokio::test]
    async fn a_panic_is_an_error_without_details() {
        let app = with_errors(Router::new().route(
            "/",
            get(async || -> &'static str { panic!("secret details") }),
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async { axum::serve(listener, app).await });
        let (status, text) = tokio::task::spawn_blocking(move || {
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .http_status_as_error(false)
                .build()
                .into();
            let mut response = agent.get(url).call().unwrap();
            let text = response.body_mut().read_to_string().unwrap();
            (response.status().as_u16(), text)
        })
        .await
        .unwrap();
        assert_eq!(status, 500);
        let body: ErrorBody = serde_json::from_str(&text).unwrap();
        assert_eq!(body.code, ErrorCode::Internal);
        assert!(!text.contains("secret"), "{text}");
    }
}

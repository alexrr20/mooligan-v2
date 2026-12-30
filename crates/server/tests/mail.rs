//! The Cloudflare email client against a fake of its API.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::{HeaderMap, StatusCode, Uri};
use scrollrack_server::mail::{MailError, Mailer};
use serde_json::{Value, json};

#[derive(Default)]
struct Seen {
    path: String,
    authorization: String,
    body: Value,
}

/// What `send_code` makes of an answer, and what it sent.
async fn send(status: u16, answer: String) -> (Result<(), MailError>, Seen) {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let see = seen.clone();
    let app = Router::new().fallback(async move |uri: Uri, headers: HeaderMap, body: String| {
        *see.lock().unwrap() = Seen {
            path: uri.path().into(),
            authorization: headers["authorization"].to_str().unwrap().into(),
            body: serde_json::from_str(&body).unwrap(),
        };
        (StatusCode::from_u16(status).unwrap(), answer)
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}/client/v4", listener.local_addr().unwrap());
    tokio::spawn(async { axum::serve(listener, app).await });
    let mailer = Mailer::cloudflare(&api, "acc1", "tok".into(), "codes@example.com".into());
    let result = mailer.send_code("ann@example.org", "012345").await;
    let seen = std::mem::take(&mut *seen.lock().unwrap());
    (result, seen)
}

/// Like the ones in Cloudflare's documentation.
fn delivery(change: (&str, Value)) -> String {
    let mut result = json!({
        "message_id": "<x@example.com>", "delivered": [], "permanent_bounces": [],
        "queued": [], "suppressed_recipients": [],
    });
    result[change.0] = change.1;
    json!({ "success": true, "errors": [], "messages": [], "result": result }).to_string()
}

#[tokio::test]
async fn a_code_is_sent() {
    for list in ["delivered", "queued"] {
        let (result, seen) = send(200, delivery((list, json!(["ann@example.org"])))).await;
        assert_eq!(result, Ok(()));
        assert_eq!(seen.path, "/client/v4/accounts/acc1/email/sending/send");
        assert_eq!(seen.authorization, "Bearer tok");
        assert_eq!(seen.body["to"], "ann@example.org");
        assert_eq!(seen.body["from"], "codes@example.com");
        for part in ["subject", "text", "html"] {
            assert!(seen.body[part].as_str().unwrap().contains("012345"));
        }
    }
}

#[tokio::test]
async fn failures_are_told_apart() {
    for list in ["permanent_bounces", "suppressed_recipients"] {
        let (result, _) = send(200, delivery((list, json!(["ann@example.org"])))).await;
        assert_eq!(result, Err(MailError::Undeliverable));
    }
    let refusal = json!({
        "success": false, "messages": [], "result": null,
        "errors": [{ "code": 10004, "message": "email.sending.error.throttled" }],
    });
    for status in [429, 200] {
        let (result, _) = send(status, refusal.to_string()).await;
        let errors = "10004 email.sending.error.throttled".into();
        assert_eq!(result, Err(MailError::Refused { status, errors }));
    }
    let (result, _) = send(502, "<html>Bad gateway</html>".into()).await;
    assert!(matches!(
        result,
        Err(MailError::Refused { status: 502, .. })
    ));

    let nobody = Mailer::cloudflare("http://127.0.0.1:1", "a", "t".into(), "f@x.test".into());
    let result = nobody.send_code("ann@example.org", "012345").await;
    assert!(matches!(result, Err(MailError::Unreachable(_))));
}

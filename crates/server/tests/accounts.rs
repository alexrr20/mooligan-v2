//! Codes, sessions and devices, over HTTP on a real database.

mod common;

use std::thread;

use common::{Call, Server, new_ip};
use scrollrack_core::sync::protocol::{ErrorCode, MIN_PROTOCOL_VERSION, PROTOCOL_VERSION};
use scrollrack_core::sync::{ApiError, Client};
use serde_json::{Value, json};

/// Something other than `code`.
fn wrong(code: &str) -> &'static str {
    if code == "000000" { "000001" } else { "000000" }
}

fn guess(email: &str, code: &str) -> Call {
    let body = json!({ "email": email, "code": code, "device_name": "Test" });
    Call::post("/v1/auth/verify", body)
}

fn request_code(server: &Server, email: &str) -> String {
    let reply = server.post("/v1/auth/code", json!({ "email": email }));
    assert_eq!(reply.status, 204, "{}", reply.text);
    server.code(email)
}

fn code_of<T>(result: Result<T, ApiError>) -> Option<ErrorCode> {
    result.err().expect("should fail").code()
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn signing_in_with_the_real_client() {
    let server = Server::start();
    let client = Client::new(&server.url).unwrap();
    client.request_code(" Ann@Example.com ").unwrap();
    let code = server.code("ann@example.com");
    let first = client
        .verify_code("ann@example.com", &format!(" {code} "), "Laptop")
        .unwrap();
    assert_eq!(first.account.email, "ann@example.com");
    assert_eq!(
        (first.account.decks, first.account.collection_copies),
        (0, 0)
    );

    // The second sign-in finds the same account.
    client.request_code("ANN@example.com").unwrap();
    let code = server.code("ann@example.com");
    let second = client
        .verify_code("ANN@example.com", &code, "Desktop")
        .unwrap();
    assert_eq!(second.account.id, first.account.id);
    assert_ne!(second.token, first.token);

    let client = client.with_token(second.token.clone());
    assert_eq!(client.account().unwrap(), second.account);
    let devices = client.devices().unwrap();
    let names: Vec<_> = devices
        .iter()
        .map(|d| (d.name.as_str(), d.current))
        .collect();
    assert_eq!(names, [("Desktop", true), ("Laptop", false)]);
    // Nothing in the database opens the door.
    assert_eq!(
        server.number("SELECT count(*) FROM sessions WHERE length(token_hash) = 32"),
        2
    );
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn codes_work_once_and_only_the_newest() {
    let server = Server::start();
    let old = request_code(&server, "a@x.test");
    let code = request_code(&server, "a@x.test");
    if old != code {
        assert_eq!(
            guess("a@x.test", &old).send(&server).error(),
            ErrorCode::InvalidCode
        );
    }
    // Nor for someone else.
    request_code(&server, "b@x.test");
    if code != server.code("b@x.test") {
        assert_eq!(
            guess("b@x.test", &code).send(&server).error(),
            ErrorCode::InvalidCode
        );
    }
    assert_eq!(guess("a@x.test", &code).send(&server).status, 200);
    assert_eq!(
        guess("a@x.test", &code).send(&server).error(),
        ErrorCode::InvalidCode
    );
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn codes_expire_and_are_cleaned_up() {
    let server = Server::start();
    let code = request_code(&server, "a@x.test");
    server.execute("UPDATE login_codes SET expires_at = now() - interval '1 second'");
    assert_eq!(
        guess("a@x.test", &code).send(&server).error(),
        ErrorCode::InvalidCode
    );
    server.execute("UPDATE rate_limits SET expires_at = now()");
    request_code(&server, "b@x.test");
    assert_eq!(server.number("SELECT count(*) FROM login_codes"), 1);
    assert_eq!(
        server.number("SELECT count(*) FROM rate_limits WHERE expires_at <= now()"),
        0
    );
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn five_wrong_guesses_end_a_code() {
    let server = Server::start();
    let code = request_code(&server, "a@x.test");
    for _ in 0..4 {
        let reply = guess("a@x.test", wrong(&code)).send(&server);
        assert_eq!(reply.error(), ErrorCode::InvalidCode);
    }
    // Four leave it working...
    assert_eq!(guess("a@x.test", &code).send(&server).status, 200);

    // ...five don't.
    let code = request_code(&server, "b@x.test");
    for _ in 0..5 {
        guess("b@x.test", wrong(&code)).send(&server);
    }
    let reply = guess("b@x.test", &code).send(&server);
    assert_eq!(reply.error(), ErrorCode::InvalidCode);
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn parallel_guesses_all_count() {
    let server = Server::start();
    let code = request_code(&server, "a@x.test");
    thread::scope(|s| {
        for _ in 0..40 {
            s.spawn(|| {
                let reply = guess("a@x.test", wrong(&code)).send(&server);
                assert_eq!(reply.error(), ErrorCode::InvalidCode);
            });
        }
    });
    assert_eq!(server.number("SELECT attempts::bigint FROM login_codes"), 5);

    // And the right code, sent many times at once, opens one session, on two
    // instances as on one.
    let code = request_code(&server, "b@x.test");
    let other = server.second_instance();
    let opened: usize = thread::scope(|s| {
        let tries: Vec<_> = (0..20)
            .map(|i| {
                let url = if i % 2 == 0 { &server.url } else { &other };
                let code = &code;
                s.spawn(move || {
                    let client = Client::new(url).unwrap();
                    usize::from(client.verify_code("b@x.test", code, "x").is_ok())
                })
            })
            .collect();
        tries.into_iter().map(|t| t.join().unwrap()).sum()
    });
    assert_eq!(opened, 1);
    assert_eq!(server.number("SELECT count(*) FROM sessions"), 1);
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn code_requests_are_limited() {
    let server = Server::start();
    let from = |ip: &str, email: &str| {
        let call = Call {
            ip: ip.into(),
            ..Call::post("/v1/auth/code", json!({ "email": email }))
        };
        call.send(&server)
    };
    server.sign_in("known@x.test");
    // Per address: known and unknown ones alike. The sign-in took one.
    for (email, left) in [("known@x.test", 4), ("new@x.test", 5)] {
        for _ in 0..left {
            let reply = from(&new_ip(), email);
            assert_eq!((reply.status, reply.text.as_str()), (204, ""));
        }
        assert_eq!(from(&new_ip(), email).error(), ErrorCode::RateLimited);
        // Other spellings don't help.
        let upper = email.to_uppercase();
        assert_eq!(from(&new_ip(), &upper).error(), ErrorCode::RateLimited);
    }
    assert_eq!(server.mails_sent(), 10);

    // Per client, at the same time.
    let ip = new_ip();
    let sent: usize = thread::scope(|s| {
        let tries: Vec<_> = (0..40)
            .map(|i| {
                let (from, ip) = (&from, &ip);
                s.spawn(move || usize::from(from(ip, &format!("u{i}@x.test")).status == 204))
            })
            .collect();
        tries.into_iter().map(|t| t.join().unwrap()).sum()
    });
    assert_eq!(sent, 30);
    assert_eq!(from(&new_ip(), "u99@x.test").status, 204);

    // Until the hour is over; the day's limit remains.
    server.execute(
        "UPDATE rate_limits SET expires_at = now() WHERE expires_at < now() + interval '2 hours'",
    );
    assert_eq!(from(&ip, "new@x.test").status, 204);
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn failed_guesses_are_limited() {
    let server = Server::start();
    // Per address, over several codes.
    for _ in 0..4 {
        let code = request_code(&server, "a@x.test");
        for _ in 0..5 {
            let reply = guess("a@x.test", wrong(&code)).send(&server);
            assert_eq!(reply.error(), ErrorCode::InvalidCode);
        }
    }
    let code = request_code(&server, "a@x.test");
    let reply = guess("a@x.test", &code).send(&server);
    assert_eq!(reply.error(), ErrorCode::RateLimited);

    // Per client, over many addresses.
    let ip = new_ip();
    let from_ip = |email: &str, code: &str| {
        let call = Call {
            ip: ip.clone(),
            ..guess(email, code)
        };
        call.send(&server)
    };
    for i in 0..30 {
        let reply = from_ip(&format!("u{i}@x.test"), "123456");
        assert_eq!(reply.error(), ErrorCode::InvalidCode);
    }
    let code = request_code(&server, "b@x.test");
    assert_eq!(from_ip("b@x.test", &code).error(), ErrorCode::RateLimited);
    assert_eq!(guess("b@x.test", &code).send(&server).status, 200);
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn successful_sign_ins_are_not_failures() {
    let server = Server::start();
    let ip = new_ip();
    for i in 0..35 {
        let email = format!("u{i}@x.test");
        let code = request_code(&server, &email);
        let call = Call {
            ip: ip.clone(),
            ..guess(&email, &code)
        };
        assert_eq!(call.send(&server).status, 200);
    }
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn logout_and_removal_end_a_session_at_once() {
    let server = Server::start();
    let (laptop, _) = server.sign_in("a@x.test");
    let (desktop, _) = server.sign_in("a@x.test");
    let (phone, _) = server.sign_in("a@x.test");

    laptop.logout().unwrap();
    assert_eq!(code_of(laptop.account()), Some(ErrorCode::Unauthorized));
    assert_eq!(code_of(laptop.logout()), Some(ErrorCode::Unauthorized));

    let devices = desktop.devices().unwrap();
    assert_eq!(devices.len(), 2);
    let other = devices.iter().find(|d| !d.current).unwrap();
    desktop.remove_device(&other.id).unwrap();
    assert_eq!(code_of(phone.devices()), Some(ErrorCode::Unauthorized));
    assert_eq!(
        code_of(desktop.remove_device(&other.id)),
        Some(ErrorCode::NotFound)
    );
    assert!(desktop.account().is_ok());
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn last_use_is_written_now_and_then() {
    let server = Server::start();
    let (client, _) = server.sign_in("a@x.test");
    let last_used = || client.devices().unwrap()[0].last_used_at;
    let first = last_used();
    assert_eq!(last_used(), first);
    server.execute("UPDATE sessions SET last_used_at = now() - interval '1 hour'");
    assert!(last_used() >= first);
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn every_refusal_is_an_error_body() {
    let server = Server::start();
    let (token, _) = server.sign_in_for_token("a@x.test");
    let signed_in = |call: Call| Call {
        token: Some(token.clone()),
        ..call
    };
    let raw = |path: &str, body: &[u8]| Call {
        body: body.to_vec(),
        ..Call::new("POST", path)
    };
    let sync = |body: Value| signed_in(Call::post("/v1/sync", body));
    let batch = |id: &str, collection: Value| json!({ "cursor": 0, "batch": { "id": id, "changes": { "collection": collection } } });
    let id = common::new_id();

    use ErrorCode::*;
    let cases = [
        // Versions, before anything else.
        (
            Call {
                version: None,
                ..Call::new("GET", "/v1/account")
            },
            UpdateRequired,
        ),
        (
            Call {
                version: Some((PROTOCOL_VERSION + 1).to_string()),
                ..Call::post("/v1/auth/code", json!({}))
            },
            UpdateRequired,
        ),
        (
            Call {
                version: Some((MIN_PROTOCOL_VERSION - 1).to_string()),
                ..sync(json!({ "cursor": 0 }))
            },
            UpdateRequired,
        ),
        (
            Call {
                version: Some("x".into()),
                ..sync(json!({ "cursor": 0 }))
            },
            UpdateRequired,
        ),
        // Addresses that don't exist, and methods.
        (Call::new("GET", "/"), NotFound),
        (Call::new("GET", "/v1/nothing"), NotFound),
        (Call::new("GET", "/v1/auth/code"), NotFound),
        (signed_in(Call::new("DELETE", "/v1/devices/x")), NotFound),
        (
            signed_in(Call::new("DELETE", &format!("/v1/devices/{id}"))),
            NotFound,
        ),
        // Tokens.
        (Call::new("GET", "/v1/account"), Unauthorized),
        (
            Call {
                token: Some("nope".into()),
                ..Call::new("GET", "/v1/devices")
            },
            Unauthorized,
        ),
        (Call::post("/v1/sync", json!({ "cursor": 0 })), Unauthorized),
        // Bodies.
        (raw("/v1/auth/code", b""), Invalid),
        (raw("/v1/auth/code", b"{"), Invalid),
        (raw("/v1/auth/code", b"\xff\xfe"), Invalid),
        (
            Call {
                json: false,
                ..Call::post("/v1/auth/code", json!({ "email": "a@x.test" }))
            },
            Invalid,
        ),
        (raw("/v1/auth/code", &[b' '; 20_000]), Invalid),
        (
            signed_in(raw("/v1/sync", &vec![b' '; 9 * 1024 * 1024])),
            Invalid,
        ),
        (sync(json!({})), Invalid),
        (sync(json!({ "cursor": -1 })), Invalid),
        (sync(json!({ "cursor": "0" })), Invalid),
        (sync(batch("x", json!([]))), Invalid),
        (
            sync(batch(
                &id,
                json!([{
                    "card_id": id, "oracle_id": id, "finish": "nonfoil", "condition": "nm",
                    "lang": "en", "delta": 0,
                }]),
            )),
            Invalid,
        ),
        (
            Call::post("/v1/auth/code", json!({ "email": "a" })),
            InvalidEmail,
        ),
        (
            Call::post(
                "/v1/auth/code",
                json!({ "email": "a@x.test\r\nBcc: b@x.test" }),
            ),
            InvalidEmail,
        ),
        (guess("a", "123456"), InvalidCode),
        (guess("a@x.test", "'; --\0"), InvalidCode),
    ];
    for (i, (call, code)) in cases.into_iter().enumerate() {
        let reply = call.send(&server);
        assert_eq!(reply.error(), code, "case {i}");
    }
    // The refused batch left nothing behind.
    assert_eq!(server.number("SELECT count(*) FROM applied_batches"), 0);

    // No version needed here.
    let health = Call {
        version: None,
        ..Call::new("GET", "/health")
    };
    assert_eq!(health.send(&server).status, 200);
}

/// Whoever hasn't updated yet goes on syncing.
#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn older_apps_are_still_served() {
    let server = Server::start();
    let (token, _) = server.sign_in_for_token("a@x.test");
    for version in MIN_PROTOCOL_VERSION..=PROTOCOL_VERSION {
        let call = Call {
            version: Some(version.to_string()),
            token: Some(token.clone()),
            ..Call::post("/v1/sync", json!({ "cursor": 0 }))
        };
        let reply = call.send(&server);
        assert_eq!(reply.status, 200, "{version}: {}", reply.text);
    }
}

/// The reason must get through even if the client is still busy sending.
#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn a_large_request_hears_why_it_is_refused() {
    let server = Server::start();
    for (version, code) in [
        (PROTOCOL_VERSION, ErrorCode::Unauthorized),
        (MIN_PROTOCOL_VERSION - 1, ErrorCode::UpdateRequired),
    ] {
        let call = Call {
            version: Some(version.to_string()),
            token: Some("gone".into()),
            body: vec![b' '; 7 * 1024 * 1024],
            ..Call::new("POST", "/v1/sync")
        };
        assert_eq!(call.send(&server).error(), code);
    }
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn internal_details_stay_internal() {
    let server = Server::start();
    let (token, _) = server.sign_in_for_token("a@x.test");
    server.execute("ALTER TABLE collection_cards RENAME TO elsewhere");
    let call = Call {
        token: Some(token),
        ..Call::new("GET", "/v1/account")
    };
    let reply = call.send(&server);
    assert_eq!(reply.error(), ErrorCode::Internal);
    assert!(!reply.text.contains("collection_cards"), "{}", reply.text);
}

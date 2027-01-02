//! A server on a database of its own, with a fake email provider.
//!
//! Tests are plain blocking functions, as the client is; the server runs on
//! a runtime in the background. They need Postgres: see tools/test-server.sh.

// Each test file uses another part of this.
#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use axum::{Json, Router, routing::post};
use scrollrack_core::sync::Client;
use scrollrack_core::sync::protocol::{
    Account, Batch, Changes, CollectionChange, DeckCategoriesChange, DeckChange, ErrorBody,
    ErrorCode, GroupCardChange, GroupChange, MAX_PAGE_ROWS, PROTOCOL_VERSION, ProfileUpdate,
    VERSION_HEADER, VerifyResponse,
};
use scrollrack_server::{App, Config, mail::Mailer};
use serde_json::{Value, json};
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection as _, Executor as _, PgConnection};
use tokio::net::TcpListener;
use tokio::runtime::Runtime;
use uuid::Uuid;

/// Each request may come from another address, so that rate limits only
/// matter where a test wants them.
const IP_HEADER: &str = "x-test-ip";

pub struct Server {
    runtime: Option<Runtime>,
    config: Config,
    pub url: String,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    /// What the fake provider was asked to send.
    mails: Arc<Mutex<Vec<Value>>>,
    admin: PgConnectOptions,
    database: String,
}

impl Server {
    pub fn start() -> Server {
        Server::with_page_rows(MAX_PAGE_ROWS)
    }

    pub fn with_page_rows(page_rows: usize) -> Server {
        Server::start_with(|config| config.page_rows = page_rows)
    }

    /// With settings changed from those of [`Server::start`].
    pub fn start_with(change: impl FnOnce(&mut Config)) -> Server {
        let url = std::env::var("TEST_DATABASE_URL")
            .expect("TEST_DATABASE_URL must be set; run tools/test-server.sh");
        let admin: PgConnectOptions = url.parse().unwrap();
        let database = format!("scrollrack_test_{}", Uuid::now_v7().simple());
        let runtime = Runtime::new().unwrap();
        let mails: Arc<Mutex<Vec<Value>>> = Arc::default();
        let mail_api = runtime.block_on(async {
            let mut conn = PgConnection::connect_with(&admin).await.unwrap();
            let create = format!("CREATE DATABASE {database}");
            conn.execute(sqlx::AssertSqlSafe(create)).await.unwrap();
            fake_mail(mails.clone()).await
        });
        let (base, _) = url.rsplit_once('/').unwrap();
        let mut config = Config {
            database_url: format!("{base}/{database}?sslmode=disable"),
            database_connections: 5,
            listen: "127.0.0.1:0".parse().unwrap(),
            auth_secret: "only for tests, only for tests, only for tests".into(),
            mailer: Mailer::cloudflare(&mail_api, "acc", "token".into(), "codes@x.test".into()),
            email_daily_limit: 1_000_000,
            client_ip_header: Some(IP_HEADER.parse().unwrap()),
            client_ip_hops: 1,
            log_forwarding: false,
            page_rows: MAX_PAGE_ROWS,
        };
        change(&mut config);
        let mut server = Server {
            runtime: Some(runtime),
            config,
            url: String::new(),
            stop: None,
            mails,
            admin,
            database,
        };
        server.launch();
        server
    }

    fn launch(&mut self) {
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let (url, serving) = self.block_on(async {
            let app = App::start(&self.config).await.unwrap();
            let listener = TcpListener::bind(self.config.listen).await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            (
                url,
                app.serve(listener, async {
                    let _ = stopped.await;
                }),
            )
        });
        self.runtime.as_ref().unwrap().spawn(serving);
        self.url = url;
        self.stop = Some(stop);
    }

    /// Stop, and start again with nothing but the database. The address
    /// changes.
    pub fn restart(&mut self) {
        drop(self.stop.take());
        self.launch();
    }

    /// Another instance on the same database.
    pub fn second_instance(&self) -> String {
        self.block_on(async {
            let app = App::start(&self.config).await.unwrap();
            let listener = TcpListener::bind(self.config.listen).await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(app.serve(listener, std::future::pending()));
            url
        })
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn block_on<T>(&self, f: impl Future<Output = T>) -> T {
        self.runtime.as_ref().unwrap().block_on(f)
    }

    pub async fn connect(&self) -> PgConnection {
        PgConnection::connect(&self.config.database_url)
            .await
            .unwrap()
    }

    /// Run SQL behind the server's back.
    pub fn execute(&self, sql: &'static str) -> u64 {
        self.block_on(async {
            let mut conn = self.connect().await;
            conn.execute(sql).await.unwrap().rows_affected()
        })
    }

    pub fn number(&self, sql: &'static str) -> i64 {
        self.block_on(async {
            let mut conn = self.connect().await;
            sqlx::query_scalar(sql).fetch_one(&mut conn).await.unwrap()
        })
    }

    /// The code last emailed to `email`.
    pub fn code(&self, email: &str) -> String {
        let mails = self.mails.lock().unwrap();
        let mail = mails.iter().rev().find(|m| m["to"] == email);
        let text = mail.expect("no mail")["text"].as_str().unwrap();
        text.split("\n\n").nth(1).unwrap().to_string()
    }

    pub fn mails_sent(&self) -> usize {
        self.mails.lock().unwrap().len()
    }

    pub fn post(&self, path: &str, body: Value) -> Reply {
        Call::post(path, body).send(self)
    }

    /// A new device on the (possibly new) account of `email`.
    pub fn sign_in(&self, email: &str) -> (Client, Account) {
        let (token, account) = self.sign_in_for_token(email);
        let client = Client::new(&self.url).unwrap().with_token(token);
        (client, account)
    }

    /// [`Server::sign_in`] as `name@x.test`, with the username `name`.
    pub fn person(&self, name: &str) -> (Client, Account) {
        let (client, account) = self.sign_in(&format!("{name}@x.test"));
        let update = ProfileUpdate {
            username: Some(name.into()),
            ..ProfileUpdate::default()
        };
        client.update_profile(&update).unwrap();
        (client, account)
    }

    pub fn sign_in_for_token(&self, email: &str) -> (String, Account) {
        let reply = self.post("/v1/auth/code", json!({ "email": email }));
        assert_eq!(reply.status, 204, "{}", reply.text);
        let code = self.code(email);
        let body = json!({ "email": email, "code": code, "device_name": "Test" });
        let reply = self.post("/v1/auth/verify", body);
        assert_eq!(reply.status, 200, "{}", reply.text);
        let verified: VerifyResponse = serde_json::from_str(&reply.text).unwrap();
        (verified.token, verified.account)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        drop(self.stop.take());
        let runtime = self.runtime.take().unwrap();
        let drop_database = format!("DROP DATABASE {} WITH (FORCE)", self.database);
        let _ = runtime.block_on(async {
            let mut conn = PgConnection::connect_with(&self.admin).await?;
            conn.execute(sqlx::AssertSqlSafe(drop_database)).await
        });
        runtime.shutdown_background();
    }
}

async fn fake_mail(mails: Arc<Mutex<Vec<Value>>>) -> String {
    let app = Router::new().route(
        "/accounts/acc/email/sending/send",
        post(async move |Json(mail): Json<Value>| {
            mails.lock().unwrap().push(mail);
            Json(json!({ "success": true, "errors": [], "result": { "permanent_bounces": [] } }))
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async { axum::serve(listener, app).await });
    url
}

/// A request the client wouldn't make.
pub struct Call {
    pub method: &'static str,
    pub path: String,
    pub body: Vec<u8>,
    pub json: bool,
    pub token: Option<String>,
    pub version: Option<String>,
    pub ip: String,
}

pub struct Reply {
    pub status: u16,
    pub text: String,
    pub headers: ureq::http::HeaderMap,
}

impl Reply {
    /// Checks that it's a proper error, too.
    pub fn error(&self) -> ErrorCode {
        let body: ErrorBody = serde_json::from_str(&self.text)
            .unwrap_or_else(|e| panic!("{e}: {} {}", self.status, self.text));
        assert_eq!(self.status, body.code.status(), "{}", self.text);
        body.code
    }
}

/// An address not used before.
pub fn new_ip() -> String {
    // The random end of a v7 UUID.
    let (_, random) = Uuid::now_v7().as_u64_pair();
    let [.., a, b, c, d] = random.to_be_bytes().map(u16::from);
    format!("2001:db8:{:x}:{:x}::1", a << 8 | b, c << 8 | d)
}

impl Call {
    pub fn new(method: &'static str, path: &str) -> Call {
        Call {
            method,
            path: path.into(),
            body: Vec::new(),
            json: true,
            token: None,
            version: Some(PROTOCOL_VERSION.to_string()),
            ip: new_ip(),
        }
    }

    pub fn post(path: &str, body: Value) -> Call {
        Call {
            body: body.to_string().into_bytes(),
            ..Call::new("POST", path)
        }
    }

    pub fn send(self, server: &Server) -> Reply {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .allow_non_standard_methods(true)
            .build()
            .into();
        let mut request = ureq::http::Request::builder()
            .method(self.method)
            .uri(format!("{}{}", server.url, self.path))
            .header(IP_HEADER, self.ip);
        if self.json {
            request = request.header("content-type", "application/json");
        }
        if let Some(version) = self.version {
            request = request.header(VERSION_HEADER, version);
        }
        if let Some(token) = self.token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let request = request.body(self.body).unwrap();
        let mut response = agent.run(request).unwrap();
        Reply {
            status: response.status().as_u16(),
            headers: response.headers().clone(),
            text: response.body_mut().read_to_string().unwrap(),
        }
    }
}

pub fn new_id() -> String {
    Uuid::now_v7().to_string()
}

pub fn batch(changes: Changes) -> Batch {
    Batch {
        id: new_id(),
        changes,
    }
}

pub fn copies(card_id: &str, delta: i64) -> CollectionChange {
    CollectionChange {
        card_id: card_id.into(),
        finish: "nonfoil".into(),
        condition: "nm".into(),
        lang: "en".into(),
        oracle_id: card_id.into(),
        delta,
    }
}

pub fn deck(id: &str, name: &str) -> DeckChange {
    DeckChange {
        id: id.into(),
        name: Some(name.into()),
        format: None,
        description: None,
        banner_card_id: None,
        banner_position: None,
        bracket: None,
        public: None,
        deleted: false,
        created_at: 1,
    }
}

pub fn categories(deck_id: &str, oracle_id: &str, names: &[&str]) -> DeckCategoriesChange {
    DeckCategoriesChange {
        deck_id: deck_id.into(),
        oracle_id: oracle_id.into(),
        categories: names.iter().map(|n| n.to_string()).collect(),
    }
}

pub fn group(id: &str, name: &str) -> GroupChange {
    GroupChange {
        id: id.into(),
        name: Some(name.into()),
        kind: "owned".into(),
        deleted: false,
        created_at: 1,
    }
}

pub fn in_group(group_id: &str, card_id: &str, quantity: i64) -> GroupCardChange {
    GroupCardChange {
        group_id: group_id.into(),
        card_id: card_id.into(),
        finish: "nonfoil".into(),
        condition: "nm".into(),
        lang: "en".into(),
        oracle_id: card_id.into(),
        quantity,
    }
}

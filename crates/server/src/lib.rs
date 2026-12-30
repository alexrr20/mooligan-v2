//! The account server: sign-in with emailed codes, sync of decks and
//! collections, friends (usernames, requests, blocks, and reading the
//! collections friends share), and public decks (views, likes and comments). [`scrollrack_protocol`] describes what it does
//! for a client.
//!
//! It keeps nothing in memory between requests. Any number of instances can
//! run on one Postgres database, and stop at any time.

mod auth;
pub mod config;
mod decks;
mod error;
mod export;
mod friends;
mod http;
mod limits;
pub mod mail;
mod secret;
mod sync;

use std::net::SocketAddr;
use std::str::FromStr;
use std::time::Duration;

use anyhow::Context;
use axum::http::HeaderName;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{Connection, Executor, PgConnection, PgPool};
use tokio::net::TcpListener;

pub use config::Config;

/// What every request needs.
#[derive(Clone)]
pub struct App {
    db: PgPool,
    key: secret::Key,
    mailer: mail::Mailer,
    email_daily_limit: i32,
    client_ip_header: Option<HeaderName>,
    client_ip_hops: usize,
    log_forwarding: bool,
    page_rows: usize,
}

impl App {
    /// Connect to the database and bring its tables up to date.
    pub async fn start(config: &Config) -> anyhow::Result<App> {
        let options = PgConnectOptions::from_str(&config.database_url)
            // Without the cause, which could repeat the password.
            .map_err(|_| anyhow::anyhow!("DATABASE_URL isn't a Postgres URL"))?
            .application_name("scrollrack-server");
        if !matches!(
            options.get_ssl_mode(),
            PgSslMode::Disable | PgSslMode::VerifyFull
        ) {
            tracing::warn!(
                "the connection to Postgres isn't verified; add sslmode=verify-full to \
                 DATABASE_URL, or sslmode=disable on a private network"
            );
        }
        tokio::time::timeout(Duration::from_secs(60), migrate(&options))
            .await
            .context("timed out setting up the database")??;
        let db = PgPoolOptions::new()
            .max_connections(config.database_connections)
            .acquire_timeout(Duration::from_secs(10))
            // Lets a database that sleeps when unused do so.
            .idle_timeout(Duration::from_secs(120))
            .after_connect(|conn, _| {
                Box::pin(async move {
                    // If an instance vanishes in the middle of a sync, its
                    // lock on the account must not stay for long.
                    conn.execute(
                        "SET idle_in_transaction_session_timeout = '30s';
                         SET statement_timeout = '60s';",
                    )
                    .await?;
                    Ok(())
                })
            })
            .connect_lazy_with(options);
        Ok(App {
            db,
            key: secret::Key::new(&config.auth_secret),
            mailer: config.mailer.clone(),
            email_daily_limit: config.email_daily_limit,
            client_ip_header: config.client_ip_header.clone(),
            client_ip_hops: config.client_ip_hops,
            log_forwarding: config.log_forwarding,
            page_rows: config.page_rows,
        })
    }

    /// Answer requests until `stop` is done, then finish those under way.
    pub async fn serve(
        self,
        listener: TcpListener,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> std::io::Result<()> {
        let db = self.db.clone();
        let service = http::router(self).into_make_service_with_connect_info::<SocketAddr>();
        axum::serve(listener, service)
            .with_graceful_shutdown(stop)
            .await?;
        db.close().await;
        Ok(())
    }
}

/// Over a connection of its own, as instances starting together wait for each
/// other here (sqlx takes a lock).
async fn migrate(options: &PgConnectOptions) -> anyhow::Result<()> {
    let mut conn = PgConnection::connect_with(options)
        .await
        .context("can't connect to the database")?;
    sqlx::migrate!()
        .run(&mut conn)
        .await
        .context("can't set up the database")?;
    conn.close().await?;
    Ok(())
}

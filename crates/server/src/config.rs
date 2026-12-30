//! Settings, from environment variables.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::str::FromStr;

use axum::http::HeaderName;
use scrollrack_protocol::MAX_PAGE_ROWS;

use crate::mail::{self, Mailer};

/// Short secrets can be guessed from a leaked database.
const MIN_SECRET: usize = 32;

#[derive(Clone)]
pub struct Config {
    pub database_url: String,
    /// Connections to Postgres, at most.
    pub database_connections: u32,
    pub listen: SocketAddr,
    /// Keys the hashes of codes and rate-limit subjects. Every instance needs
    /// the same one.
    pub auth_secret: String,
    pub mailer: Mailer,
    /// Most emails sent per day, to anyone: registration is open, so this
    /// bounds what abuse can cost.
    pub email_daily_limit: i32,
    /// Header in which a trusted proxy puts the client's address. Without
    /// it the connection's own address counts: anyone can send a header.
    pub client_ip_header: Option<HeaderName>,
    /// Proxies that add to that header, ours included: the client's address
    /// is this many entries from the end of the list. 1 when only the host's
    /// proxy adds one; 2 with e.g. a CDN in front of it.
    pub client_ip_hops: usize,
    /// Log the usual forwarding headers of every request, to find out which
    /// one the host's proxy sets. They hold addresses: only turn it on
    /// for a moment.
    pub log_forwarding: bool,
    /// Most rows per sync response. Not a setting; tests use small pages.
    pub page_rows: usize,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("{0} must be set: {1}")]
    Missing(&'static str, &'static str),
    #[error("{0} is wrong: {1}")]
    Invalid(&'static str, &'static str),
}

use ConfigError::{Invalid, Missing};

impl Config {
    pub fn from_env() -> Result<Config, ConfigError> {
        Config::read(|name| std::env::var(name).ok())
    }

    fn read(var: impl Fn(&str) -> Option<String>) -> Result<Config, ConfigError> {
        // Deployment tools like to pass unset variables as empty ones.
        let var = |name: &str| {
            var(name)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let require = |name, what| var(name).ok_or(Missing(name, what));

        let database_url = require("DATABASE_URL", "postgres://user:password@host/database")?;
        let database_connections =
            number(var("DATABASE_MAX_CONNECTIONS"), 5).filter(|n| (1..=1000).contains(n));
        let listen = match (var("LISTEN_ADDR"), var("PORT")) {
            (Some(addr), _) => addr
                .parse()
                .map_err(|_| Invalid("LISTEN_ADDR", "expected an address like 0.0.0.0:8787"))?,
            (None, port @ Some(_)) => {
                let port = number(port, 0).ok_or(Invalid("PORT", "expected a port number"))?;
                SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port)
            }
            (None, None) => SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8787),
        };
        let auth_secret = require(
            "AUTH_SECRET",
            "a random secret, e.g. `openssl rand -hex 32`",
        )?;
        if auth_secret.len() < MIN_SECRET {
            return Err(Invalid("AUTH_SECRET", "use at least 32 characters"));
        }
        let sender = || {
            let from = require("EMAIL_FROM", "the sender's address")?;
            if !from.contains('@') {
                return Err(Invalid("EMAIL_FROM", "expected an email address"));
            }
            Ok(from)
        };
        let mailer = match require(
            "EMAIL_PROVIDER",
            "`resend` or `cloudflare`, or `log` to only write codes to the log (development)",
        )?
        .as_str()
        {
            "log" => Mailer::Log,
            "resend" => {
                let from = sender()?;
                let key = require("RESEND_API_KEY", "needed to send email")?;
                Mailer::resend(mail::RESEND_API, key, from)
            }
            "cloudflare" => {
                let from = sender()?;
                let account = require("CLOUDFLARE_ACCOUNT_ID", "needed to send email")?;
                if !account.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    return Err(Invalid(
                        "CLOUDFLARE_ACCOUNT_ID",
                        "expected letters and digits",
                    ));
                }
                let token = require("CLOUDFLARE_API_TOKEN", "needed to send email")?;
                Mailer::cloudflare(mail::CLOUDFLARE_API, &account, token, from)
            }
            _ => {
                return Err(Invalid(
                    "EMAIL_PROVIDER",
                    "expected `resend`, `cloudflare` or `log`",
                ));
            }
        };
        let email_daily_limit = number(var("EMAIL_DAILY_LIMIT"), 500)
            .filter(|n| (1..=1_000_000).contains(n))
            .ok_or(Invalid(
                "EMAIL_DAILY_LIMIT",
                "expected a number from 1 to 1000000",
            ))?;
        let client_ip_hops = number(var("CLIENT_IP_HOPS"), 1)
            .filter(|n| (1..=10).contains(n))
            .ok_or(Invalid("CLIENT_IP_HOPS", "expected a number from 1 to 10"))?;
        let log_forwarding = match var("LOG_FORWARDING_HEADERS").as_deref() {
            None | Some("0" | "false") => false,
            Some("1" | "true") => true,
            Some(_) => return Err(Invalid("LOG_FORWARDING_HEADERS", "expected 1 or 0")),
        };
        let client_ip_header = var("CLIENT_IP_HEADER")
            .map(|name| HeaderName::from_str(&name))
            .transpose()
            .map_err(|_| Invalid("CLIENT_IP_HEADER", "expected a header name"))?;
        Ok(Config {
            database_url,
            database_connections: database_connections.ok_or(Invalid(
                "DATABASE_MAX_CONNECTIONS",
                "expected a number from 1 to 1000",
            ))?,
            listen,
            auth_secret,
            mailer,
            email_daily_limit,
            client_ip_header,
            client_ip_hops,
            log_forwarding,
            page_rows: MAX_PAGE_ROWS,
        })
    }
}

/// `None` if it's set but isn't a number.
fn number<T: FromStr>(value: Option<String>, default: T) -> Option<T> {
    match value {
        Some(v) => v.parse().ok(),
        None => Some(default),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &[(&str, &str)] = &[
        ("DATABASE_URL", "postgres://localhost/scrollrack"),
        ("AUTH_SECRET", "0123456789abcdef0123456789abcdef"),
        ("EMAIL_PROVIDER", "log"),
    ];

    fn read(changes: &[(&str, &str)]) -> Result<Config, ConfigError> {
        Config::read(|name| {
            (changes.iter().chain(GOOD))
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.to_string())
        })
    }

    fn problem(changes: &[(&str, &str)]) -> &'static str {
        match read(changes) {
            Ok(_) => "",
            Err(Missing(name, _) | Invalid(name, _)) => name,
        }
    }

    #[test]
    fn defaults_are_private() {
        let config = read(&[]).unwrap();
        assert!(config.listen.ip().is_loopback());
        assert!(config.client_ip_header.is_none());
        assert!(!config.log_forwarding);
        assert_eq!(config.client_ip_hops, 1);
    }

    #[test]
    fn a_port_listens_everywhere_and_an_address_wins() {
        let listen = |changes| read(changes).unwrap().listen.to_string();
        assert_eq!(listen(&[("PORT", "9000")]), "0.0.0.0:9000");
        assert_eq!(
            listen(&[("PORT", "9000"), ("LISTEN_ADDR", "127.0.0.1:1")]),
            "127.0.0.1:1"
        );
    }

    #[test]
    fn bad_settings_are_named() {
        for name in ["DATABASE_URL", "AUTH_SECRET", "EMAIL_PROVIDER"] {
            assert_eq!(problem(&[(name, "")]), name);
        }
        for (name, value) in [
            ("AUTH_SECRET", "short"),
            ("EMAIL_PROVIDER", "smtp"),
            ("LISTEN_ADDR", "here"),
            ("PORT", "http"),
            ("DATABASE_MAX_CONNECTIONS", "0"),
            ("CLIENT_IP_HEADER", "not a header"),
            ("CLIENT_IP_HOPS", "0"),
            ("EMAIL_DAILY_LIMIT", "0"),
            ("LOG_FORWARDING_HEADERS", "yes"),
        ] {
            assert_eq!(problem(&[(name, value)]), name);
        }
    }

    #[test]
    fn email_providers_need_all_their_settings() {
        needs_all(&[
            ("EMAIL_PROVIDER", "resend"),
            ("EMAIL_FROM", "codes@example.com"),
            ("RESEND_API_KEY", "k"),
        ]);
        needs_all(&[
            ("EMAIL_PROVIDER", "cloudflare"),
            ("EMAIL_FROM", "codes@example.com"),
            ("CLOUDFLARE_ACCOUNT_ID", "abc123"),
            ("CLOUDFLARE_API_TOKEN", "t"),
        ]);
    }

    fn needs_all(all: &[(&str, &str)]) {
        assert!(read(all).is_ok());
        for missing in 1..all.len() {
            let mut some = all.to_vec();
            let (name, _) = some.remove(missing);
            assert_eq!(problem(&some), name);
        }
    }
}

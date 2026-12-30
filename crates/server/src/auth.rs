//! Signing in with emailed codes, and devices.

use std::net::IpAddr;

use scrollrack_protocol::{
    Account, Device, ErrorCode, MAX_DEVICE_NAME, VerifyRequest, VerifyResponse, validate::clip,
};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::App;
use crate::error::{ApiError, ApiResult};
use crate::limits::{self, CODES_PER_EMAIL, CODES_PER_IP, FAILURES_PER_EMAIL, FAILURES_PER_IP};
use crate::secret;

const CODE_MINUTES: i32 = 10;
/// Wrong guesses before a code stops working.
const MAX_ATTEMPTS: i32 = 5;
/// How stale a device's `last_used_at` may get.
const TOUCH_MINUTES: i32 = 5;

/// A signed-in device: what its token stands for. The only place a user id
/// comes from.
#[derive(Clone)]
pub struct Session {
    pub id: Uuid,
    pub user_id: Uuid,
    pub email: String,
}

/// Email a new code, replacing an older one. Never looks at whether there's
/// an account, so it can't give that away.
pub async fn request_code(app: &App, email: &str, ip: IpAddr) -> ApiResult<()> {
    let email = normalize_email(email)
        .ok_or_else(|| ApiError::new(ErrorCode::InvalidEmail, "not an email address"))?;
    if CODES_PER_IP
        .take(&app.db, &app.key, &ip_subject(ip))
        .await?
        .is_none()
    {
        return Err(rate_limited());
    }
    for limit in &CODES_PER_EMAIL {
        if limit.take(&app.db, &app.key, &email).await?.is_none() {
            return Err(rate_limited());
        }
    }
    // Last, so refusals above don't count.
    if limits::emails_per_day(app.email_daily_limit)
        .take(&app.db, &app.key, "everyone")
        .await?
        .is_none()
    {
        tracing::error!(
            "the daily limit of {} emails is reached; no more codes until it resets \
             (EMAIL_DAILY_LIMIT)",
            app.email_daily_limit
        );
        return Err(rate_limited());
    }
    // Codes and most counters come from here (the rest from `decks.rs`).
    if let Err(e) = limits::clean_up(&app.db).await {
        tracing::warn!("cleaning up failed: {e}");
    }

    let code = secret::new_code().map_err(ApiError::internal)?;
    sqlx::query(
        "INSERT INTO login_codes (email, code_hash, expires_at)
         VALUES ($1, $2, now() + make_interval(mins => $3))
         ON CONFLICT (email) DO UPDATE SET
             code_hash = excluded.code_hash, expires_at = excluded.expires_at, attempts = 0",
    )
    .bind(&email)
    .bind(app.key.hash(&["code", &email, &code]))
    .bind(CODE_MINUTES)
    .execute(&app.db)
    .await?;
    app.mailer.send_code(&email, &code).await.map_err(|e| {
        tracing::error!("sending a code failed: {e}");
        ApiError::new(ErrorCode::EmailFailed, "the email couldn't be sent")
    })
}

/// Trade a code for a token, creating the account if it's the first time.
pub async fn verify(app: &App, request: &VerifyRequest, ip: IpAddr) -> ApiResult<VerifyResponse> {
    let email = normalize_email(&request.email).ok_or_else(invalid_code)?;
    // Counted as a failure until it proves not to be, so that parallel
    // guesses all count.
    let ip = ip_subject(ip);
    let Some(window) = FAILURES_PER_IP.take(&app.db, &app.key, &ip).await? else {
        return Err(rate_limited());
    };

    let mut tx = app.db.begin().await?;
    // The lock puts guesses at one code in line: each sees the attempts of
    // the one before, and only one can use the code up. Taken before the
    // user's row, as in `delete_account`.
    let live: Option<(Vec<u8>,)> = sqlx::query_as(
        "SELECT code_hash FROM login_codes
         WHERE email = $1 AND expires_at > now() AND attempts < $2 FOR UPDATE",
    )
    .bind(&email)
    .bind(MAX_ATTEMPTS)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((code_hash,)) = live else {
        return Err(invalid_code());
    };
    if FAILURES_PER_EMAIL
        .is_used_up(&mut *tx, &app.key, &email)
        .await?
    {
        return Err(rate_limited());
    }
    if !app
        .key
        .matches(&["code", &email, &request.code], &code_hash)
    {
        sqlx::query("UPDATE login_codes SET attempts = attempts + 1 WHERE email = $1")
            .bind(&email)
            .execute(&mut *tx)
            .await?;
        FAILURES_PER_EMAIL.take(&mut *tx, &app.key, &email).await?;
        tx.commit().await?;
        return Err(invalid_code());
    }

    sqlx::query("DELETE FROM login_codes WHERE email = $1")
        .bind(&email)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO users (id, email) VALUES ($1, $2) ON CONFLICT (email) DO NOTHING")
        .bind(Uuid::now_v7())
        .bind(&email)
        .execute(&mut *tx)
        .await?;
    let user_id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
        .bind(&email)
        .fetch_one(&mut *tx)
        .await?;
    let token = secret::new_token().map_err(ApiError::internal)?;
    sqlx::query(
        "INSERT INTO sessions (id, user_id, token_hash, device_name) VALUES ($1, $2, $3, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(user_id)
    .bind(secret::token_hash(&token))
    .bind(device_name(&request.device_name))
    .execute(&mut *tx)
    .await?;
    let account = account(&mut tx, user_id, &email).await?;
    tx.commit().await?;

    // Signed in already, whatever happens to the counter.
    if let Err(e) = FAILURES_PER_IP
        .give_back(&app.db, &app.key, &ip, window)
        .await
    {
        tracing::warn!("giving back an attempt failed: {e}");
    }
    Ok(VerifyResponse { token, account })
}

/// The device a token belongs to, if it's still signed in.
pub async fn session(app: &App, token: &str) -> ApiResult<Option<Session>> {
    let found: Option<(Uuid, Uuid, String, bool)> = sqlx::query_as(
        "SELECT s.id, s.user_id, u.email, s.last_used_at < now() - make_interval(mins => $2)
         FROM sessions s JOIN users u ON u.id = s.user_id
         WHERE s.token_hash = $1",
    )
    .bind(secret::token_hash(token))
    .bind(TOUCH_MINUTES)
    .fetch_optional(&app.db)
    .await?;
    let Some((id, user_id, email, stale)) = found else {
        return Ok(None);
    };
    if stale {
        sqlx::query("UPDATE sessions SET last_used_at = now() WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await?;
    }
    Ok(Some(Session { id, user_id, email }))
}

pub async fn account(db: &mut PgConnection, user_id: Uuid, email: &str) -> sqlx::Result<Account> {
    let (decks, copies): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM decks WHERE user_id = $1 AND NOT deleted),
                (SELECT coalesce(sum(quantity), 0)::bigint FROM collection_cards
                 WHERE user_id = $1)",
    )
    .bind(user_id)
    .fetch_one(db)
    .await?;
    Ok(Account {
        id: user_id.to_string(),
        email: email.to_string(),
        decks: decks.unsigned_abs(),
        collection_copies: copies.unsigned_abs(),
    })
}

/// Most recently used first.
pub async fn devices(app: &App, session: &Session) -> sqlx::Result<Vec<Device>> {
    let rows: Vec<(Uuid, String, i64, i64)> = sqlx::query_as(
        "SELECT id, device_name, (extract(epoch FROM created_at) * 1000)::bigint,
                (extract(epoch FROM last_used_at) * 1000)::bigint
         FROM sessions WHERE user_id = $1 ORDER BY last_used_at DESC, id DESC",
    )
    .bind(session.user_id)
    .fetch_all(&app.db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name, created_at, last_used_at)| Device {
            id: id.to_string(),
            name,
            created_at,
            last_used_at,
            current: id == session.id,
        })
        .collect())
}

/// Delete the account and everything in it: devices, decks, collection,
/// friends, requests and blocks, and what it wrote on others' decks. Waits for a sync under way to finish.
pub async fn delete_account(app: &App, session: &Session) -> sqlx::Result<()> {
    let mut tx = app.db.begin().await?;
    // The code first, then the user, as `verify` takes them: the other way
    // round, a sign-in in between waits for us while we wait for it.
    sqlx::query("DELETE FROM login_codes WHERE email = $1")
        .bind(&session.email)
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE")
        .bind(session.user_id)
        .execute(&mut *tx)
        .await?;
    crate::friends::forget(&mut tx, session.user_id).await?;
    crate::decks::forget(&mut tx, session.user_id).await?;
    // The rest goes with it (`ON DELETE CASCADE`).
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(session.user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    // The id, not the address: after restoring a backup, these lines say
    // which accounts to delete again.
    tracing::info!("deleted account {}", session.user_id);
    Ok(())
}

/// Sign out one of the user's devices; false if it isn't theirs.
pub async fn remove_device(app: &App, user_id: Uuid, device: Uuid) -> sqlx::Result<bool> {
    let done = sqlx::query("DELETE FROM sessions WHERE id = $1 AND user_id = $2")
        .bind(device)
        .bind(user_id)
        .execute(&app.db)
        .await?;
    Ok(done.rows_affected() > 0)
}

fn rate_limited() -> ApiError {
    ApiError::new(ErrorCode::RateLimited, "too many attempts")
}

fn invalid_code() -> ApiError {
    ApiError::new(ErrorCode::InvalidCode, "wrong or expired code")
}

/// Who an address counts as. One IPv6 customer has at least a /64 to pick
/// addresses from.
fn ip_subject(ip: IpAddr) -> String {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => {
            let [a, b, c, d, ..] = ip.segments();
            format!("{a:x}:{b:x}:{c:x}:{d:x}::/64")
        }
    }
}

/// The one spelling an address is stored and looked up with, or `None` if it
/// can't be one. Only the code can tell whether it exists; this keeps out
/// typos and anything a mail API might read as more than a plain address.
fn normalize_email(email: &str) -> Option<String> {
    let email = email.trim().to_ascii_lowercase();
    let (local, domain) = email.split_once('@')?;
    let local_ok = (1..=64).contains(&local.len())
        && local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".!#$%&'*+/=?^_`{|}~-".contains(&b));
    let label_ok = |label: &str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    let domain_ok = domain.contains('.') && domain.split('.').all(label_ok);
    (email.len() <= 254 && local_ok && domain_ok).then_some(email)
}

/// Safe to print in a terminal.
fn device_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    match name.trim() {
        "" => "Unnamed device".into(),
        name => clip(name, MAX_DEVICE_NAME),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emails_have_one_spelling() {
        assert_eq!(
            normalize_email(" Ann.O'Neil+mtg@Example.CO.uk\n").as_deref(),
            Some("ann.o'neil+mtg@example.co.uk")
        );
        let long = format!("a@{}.com", "b.".repeat(125));
        for bad in [
            "",
            "@",
            "a@",
            "@b.com",
            "a@b",
            "a@b..com",
            "a@.com",
            "a@b.com.",
            "a b@c.com",
            "a@b@c.com",
            "a@-b.com",
            "Ann <a@b.com>",
            "a@b.com,c@d.com",
            "a\r\n@b.com",
            "a\0@b.com",
            "é@b.com",
            &long,
        ] {
            assert_eq!(normalize_email(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn device_names_are_printable() {
        assert_eq!(device_name(" \u{1b}[31mMac\n "), "[31mMac");
        assert_eq!(device_name("\t"), "Unnamed device");
        assert_eq!(
            device_name(&"é".repeat(500)).chars().count(),
            MAX_DEVICE_NAME
        );
    }

    #[test]
    fn ipv6_neighbors_count_as_one() {
        let subject = |ip: &str| ip_subject(ip.parse().unwrap());
        assert_eq!(subject("2001:db8:1:2::1"), subject("2001:db8:1:2:ffff::9"));
        assert_ne!(subject("2001:db8:1:2::1"), subject("2001:db8:1:3::1"));
        assert_eq!(subject("::ffff:1.2.3.4"), subject("1.2.3.4"));
    }
}

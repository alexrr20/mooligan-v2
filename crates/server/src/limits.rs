//! Rate limits: counters in Postgres, as instances come and go.

use sqlx::{Executor, PgPool, Postgres};

use crate::secret::Key;

/// At most `max` times per `seconds`, counted from the first one.
pub struct Limit {
    /// Part of the stored key: a changed name starts counting anew.
    name: &'static str,
    max: i32,
    seconds: i32,
}

const HOUR: i32 = 60 * 60;
const DAY: i32 = 24 * HOUR;

// A code is one in a million. 20 wrong guesses a day per address make a 0.7%
// chance after a year of trying, and the owner gets an email for each code.

/// Emails to one address. These count the same whether or not it has an
/// account.
pub const CODES_PER_EMAIL: [Limit; 2] = [
    Limit {
        name: "codes/email/hour",
        max: 5,
        seconds: HOUR,
    },
    Limit {
        name: "codes/email/day",
        max: 15,
        seconds: DAY,
    },
];
pub const CODES_PER_IP: Limit = Limit {
    name: "codes/ip",
    max: 30,
    seconds: HOUR,
};
/// Wrong guesses, over all the codes sent to an address.
pub const FAILURES_PER_EMAIL: Limit = Limit {
    name: "failures/email",
    max: 20,
    seconds: DAY,
};
/// Wrong guesses for any address.
pub const FAILURES_PER_IP: Limit = Limit {
    name: "failures/ip",
    max: 30,
    seconds: HOUR,
};

/// Emails to anyone, per day.
pub fn emails_per_day(max: i32) -> Limit {
    Limit {
        name: "emails/day",
        max,
        seconds: DAY,
    }
}

impl Limit {
    fn bucket(&self, key: &Key, subject: &str) -> Vec<u8> {
        key.hash(&["limit", self.name, subject])
    }

    /// Count one more for `subject`; false if that's too many. Atomic, so
    /// parallel requests can't get past `max`.
    pub async fn take(
        &self,
        db: impl Executor<'_, Database = Postgres>,
        key: &Key,
        subject: &str,
    ) -> sqlx::Result<bool> {
        let count: i32 = sqlx::query_scalar(
            "INSERT INTO rate_limits AS l (bucket, count, expires_at)
             VALUES ($1, 1, now() + make_interval(secs => $2))
             ON CONFLICT (bucket) DO UPDATE SET
                 count = CASE WHEN l.expires_at <= now() THEN 1 ELSE least(l.count, $3) + 1 END,
                 expires_at = CASE WHEN l.expires_at <= now() THEN excluded.expires_at
                                   ELSE l.expires_at END
             RETURNING count",
        )
        .bind(self.bucket(key, subject))
        .bind(f64::from(self.seconds))
        .bind(self.max)
        .fetch_one(db)
        .await?;
        Ok(count <= self.max)
    }

    /// Undo one [`Limit::take`].
    pub async fn give_back(
        &self,
        db: impl Executor<'_, Database = Postgres>,
        key: &Key,
        subject: &str,
    ) -> sqlx::Result<()> {
        sqlx::query("UPDATE rate_limits SET count = count - 1 WHERE bucket = $1 AND count > 0")
            .bind(self.bucket(key, subject))
            .execute(db)
            .await?;
        Ok(())
    }

    /// Whether `subject` has none left, without counting.
    pub async fn is_used_up(
        &self,
        db: impl Executor<'_, Database = Postgres>,
        key: &Key,
        subject: &str,
    ) -> sqlx::Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM rate_limits
                            WHERE bucket = $1 AND count >= $2 AND expires_at > now())",
        )
        .bind(self.bucket(key, subject))
        .bind(self.max)
        .fetch_one(db)
        .await
    }
}

/// Drop expired codes and counters, some at a time. Rows another request is
/// using are left for later, so this never waits.
pub async fn clean_up(db: &PgPool) -> sqlx::Result<()> {
    for sql in [
        "DELETE FROM rate_limits WHERE bucket IN (
             SELECT bucket FROM rate_limits WHERE expires_at <= now()
             LIMIT 1000 FOR UPDATE SKIP LOCKED)",
        "DELETE FROM login_codes WHERE email IN (
             SELECT email FROM login_codes WHERE expires_at <= now()
             LIMIT 1000 FOR UPDATE SKIP LOCKED)",
    ] {
        sqlx::query(sql).execute(db).await?;
    }
    Ok(())
}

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

/// Friend requests one account sends. Every attempt counts, those for names
/// nobody has included, so that usernames can't be tried out fast.
pub const FRIEND_REQUESTS_PER_USER: Limit = Limit {
    name: "friend-requests/user",
    max: 100,
    seconds: DAY,
};

/// Comments one account writes. A retry counts too.
pub const COMMENTS_PER_USER: Limit = Limit {
    name: "comments/user",
    max: 200,
    seconds: DAY,
};

/// Views one person adds to one deck. As the counters expire, so does the
/// trace of who looked at what.
pub const DECK_VIEWS: Limit = Limit {
    name: "deck-views/user/deck",
    max: 1,
    seconds: DAY,
};

/// Emails to anyone, per day.
pub fn emails_per_day(max: i32) -> Limit {
    Limit {
        name: "emails/day",
        max,
        seconds: DAY,
    }
}

/// Which run of a counter a [`Limit::take`] counted in: when it ends, in
/// microseconds (exact, unlike a float).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window(i64);

impl Limit {
    fn bucket(&self, key: &Key, subject: &str) -> Vec<u8> {
        key.hash(&["limit", self.name, subject])
    }

    /// Count one more for `subject`; `None` if that's too many. Atomic, so
    /// parallel requests can't get past `max`.
    pub async fn take(
        &self,
        db: impl Executor<'_, Database = Postgres>,
        key: &Key,
        subject: &str,
    ) -> sqlx::Result<Option<Window>> {
        let (count, window): (i32, i64) = sqlx::query_as(
            "INSERT INTO rate_limits AS l (bucket, count, expires_at)
             VALUES ($1, 1, now() + make_interval(secs => $2))
             ON CONFLICT (bucket) DO UPDATE SET
                 count = CASE WHEN l.expires_at <= now() THEN 1 ELSE least(l.count, $3) + 1 END,
                 expires_at = CASE WHEN l.expires_at <= now() THEN excluded.expires_at
                                   ELSE l.expires_at END
             RETURNING count, (extract(epoch FROM expires_at) * 1000000)::bigint",
        )
        .bind(self.bucket(key, subject))
        .bind(f64::from(self.seconds))
        .bind(self.max)
        .fetch_one(db)
        .await?;
        Ok((count <= self.max).then_some(Window(window)))
    }

    /// Undo one [`Limit::take`], unless its window is over: a newer one
    /// didn't count it.
    pub async fn give_back(
        &self,
        db: impl Executor<'_, Database = Postgres>,
        key: &Key,
        subject: &str,
        window: Window,
    ) -> sqlx::Result<()> {
        sqlx::query(
            "UPDATE rate_limits SET count = count - 1
             WHERE bucket = $1 AND count > 0
               AND (extract(epoch FROM expires_at) * 1000000)::bigint = $2",
        )
        .bind(self.bucket(key, subject))
        .bind(window.0)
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

#[cfg(test)]
mod tests {
    use sqlx::{Connection as _, PgConnection};

    use super::*;

    #[test]
    #[ignore = "needs Postgres: tools/test-server.sh"]
    fn giving_back_only_undoes_its_own_window() {
        let url = std::env::var("TEST_DATABASE_URL")
            .expect("TEST_DATABASE_URL must be set; run tools/test-server.sh");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut db = PgConnection::connect(&url).await.unwrap();
            // Seen first, and gone with the connection.
            db.execute(
                "CREATE TEMPORARY TABLE rate_limits (
                     bucket bytea PRIMARY KEY, count int NOT NULL,
                     expires_at timestamptz NOT NULL)",
            )
            .await
            .unwrap();
            let key = Key::new("only for tests, only for tests, only for tests");
            let count = async |db: &mut PgConnection| -> i32 {
                sqlx::query_scalar("SELECT count FROM rate_limits")
                    .fetch_one(db)
                    .await
                    .unwrap()
            };

            let first = FAILURES_PER_IP.take(&mut db, &key, "ip").await.unwrap();
            FAILURES_PER_IP.take(&mut db, &key, "ip").await.unwrap();
            FAILURES_PER_IP
                .give_back(&mut db, &key, "ip", first.unwrap())
                .await
                .unwrap();
            assert_eq!(count(&mut db).await, 1);

            // The window ends, and another attempt starts the next one.
            db.execute("UPDATE rate_limits SET expires_at = now() - interval '1 second'")
                .await
                .unwrap();
            let second = FAILURES_PER_IP.take(&mut db, &key, "ip").await.unwrap();
            assert_eq!(count(&mut db).await, 1);
            FAILURES_PER_IP
                .give_back(&mut db, &key, "ip", first.unwrap())
                .await
                .unwrap();
            assert_eq!(
                count(&mut db).await,
                1,
                "the old attempt isn't in this window"
            );
            FAILURES_PER_IP
                .give_back(&mut db, &key, "ip", second.unwrap())
                .await
                .unwrap();
            assert_eq!(count(&mut db).await, 0);
        });
    }
}

//! Deletes verification rows once nothing needs them any more.
//!
//! Homegate keeps a row per verification only to enforce rate limits (and, for
//! Lightning, to hand the signup code to the client that paid). This module is
//! the whole retention policy: each rule below names the reader that needs the
//! rows and deletes them once that reader no longer looks at them. The README's
//! "Data retention" section is the operator-facing copy; keep it in step.
//!
//! Unpaid Lightning verifications hold no signup code and are kept: an invoice
//! paid while homegate was down is still honoured when it comes back.

use std::time::Duration;

use chrono::{NaiveDateTime, TimeDelta, Utc};
use tokio::task::JoinHandle;

use crate::apple_verification::APPLE_VERIFICATIONS_TABLE;
use crate::google_verification::GOOGLE_VERIFICATIONS_TABLE;
use crate::infrastructure::sql::SqlDb;
use crate::ip_verification::IP_VERIFICATIONS_TABLE;
use crate::shared::VerificationTable;
use crate::shared::rate_limited_signup_issuer::ANNUAL_WINDOW_DAYS;

const PRUNE_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// How long rows read by the weekly and annual rate limits are kept.
const RATE_LIMIT_RETENTION: TimeDelta = TimeDelta::days(ANNUAL_WINDOW_DAYS);

/// How long an SMS session that did not end in a verification is kept. Prelude
/// expires a session long before this, so no open session is cut short.
const UNVERIFIED_SMS_RETENTION: TimeDelta = TimeDelta::days(7);

/// How long a paid Lightning verification, and with it the signup code, is
/// kept for the client to fetch.
const PAID_LIGHTNING_RETENTION: TimeDelta = TimeDelta::days(7);

/// Tables written by `RateLimitedSignupIssuer`, which counts rows by `created_at`.
const SIGNUP_ISSUER_TABLES: [VerificationTable; 3] = [
    IP_VERIFICATIONS_TABLE,
    GOOGLE_VERIFICATIONS_TABLE,
    APPLE_VERIFICATIONS_TABLE,
];

/// Prune now and then every hour, for as long as the returned task runs.
///
/// All tables are pruned whether or not their route is enabled, so the rows of
/// a route that was switched off still expire.
pub fn spawn_pruner(db: SqlDb) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(PRUNE_INTERVAL);
        loop {
            interval.tick().await;
            match prune_expired_rows(&db, Utc::now().naive_utc()).await {
                Ok(0) => tracing::debug!("No expired verification rows to delete"),
                Ok(deleted) => tracing::info!(deleted, "Deleted expired verification rows"),
                // Not fatal: the next run deletes whatever this one left.
                Err(error) => {
                    tracing::error!(%error, "Failed to delete expired verification rows")
                }
            }
        }
    })
}

/// Delete every row that is past its retention at `now`. Returns the number of
/// rows deleted.
async fn prune_expired_rows(db: &SqlDb, now: NaiveDateTime) -> Result<u64, sqlx::Error> {
    let mut deleted = 0;

    deleted += delete_before(
        db,
        "DELETE FROM sms_verifications WHERE status = 'VERIFIED' AND finalised_at < $1",
        now - RATE_LIMIT_RETENTION,
    )
    .await?;
    deleted += delete_before(
        db,
        "DELETE FROM sms_verifications \
         WHERE status <> 'VERIFIED' AND COALESCE(finalised_at, created_at) < $1",
        now - UNVERIFIED_SMS_RETENTION,
    )
    .await?;
    for table in SIGNUP_ISSUER_TABLES {
        deleted += delete_before(
            db,
            &format!("DELETE FROM {} WHERE created_at < $1", table.name),
            now - RATE_LIMIT_RETENTION,
        )
        .await?;
    }
    deleted += delete_before(
        db,
        "DELETE FROM lightning_verifications WHERE finalised_at < $1",
        now - PAID_LIGHTNING_RETENTION,
    )
    .await?;

    Ok(deleted)
}

async fn delete_before(
    db: &SqlDb,
    statement: &str,
    cutoff: NaiveDateTime,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(statement)
        .bind(cutoff)
        .execute(db.pool())
        .await?;
    Ok(result.rows_affected())
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::*;

    const MINUTE: TimeDelta = TimeDelta::minutes(1);

    async fn insert_sms(
        db: &SqlDb,
        label: &str,
        status: &str,
        created_at: NaiveDateTime,
        finalised_at: Option<NaiveDateTime>,
    ) {
        sqlx::query(
            "INSERT INTO sms_verifications (phone_number_hash, status, created_at, finalised_at) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(label)
        .bind(status)
        .bind(created_at)
        .bind(finalised_at)
        .execute(db.pool())
        .await
        .unwrap();
    }

    fn payment_hash(label: &str) -> String {
        format!("{label:0>64}")
    }

    async fn insert_lightning(db: &SqlDb, label: &str, finalised_at: Option<NaiveDateTime>) {
        sqlx::query(
            "INSERT INTO lightning_verifications \
             (payment_hash, amount_sat, signup_code, expires_at, created_at, finalised_at) \
             VALUES ($1, 1000, $2, $3, $3, $4)",
        )
        .bind(payment_hash(label))
        .bind(finalised_at.map(|_| "signup-code"))
        // Created and expired long ago: age alone must not delete a row.
        .bind(Utc::now().naive_utc() - TimeDelta::days(1000))
        .bind(finalised_at)
        .execute(db.pool())
        .await
        .unwrap();
    }

    async fn remaining(db: &SqlDb, table: &str, label_column: &str) -> Vec<String> {
        sqlx::query_scalar(&format!(
            "SELECT {label_column}::text FROM {table} ORDER BY 1"
        ))
        .fetch_all(db.pool())
        .await
        .unwrap()
    }

    #[sqlx::test]
    async fn verified_sms_sessions_are_kept_for_the_annual_window(pool: PgPool) {
        let db = SqlDb::test(pool).await;
        let now = Utc::now().naive_utc();
        let long_ago = now - TimeDelta::days(1000);
        let cutoff = now - RATE_LIMIT_RETENTION;
        insert_sms(&db, "expired", "VERIFIED", long_ago, Some(cutoff - MINUTE)).await;
        insert_sms(&db, "kept", "VERIFIED", long_ago, Some(cutoff + MINUTE)).await;

        let deleted = prune_expired_rows(&db, now).await.unwrap();

        assert_eq!(deleted, 1);
        assert_eq!(
            remaining(&db, "sms_verifications", "phone_number_hash").await,
            ["kept"]
        );
    }

    #[sqlx::test]
    async fn unverified_sms_sessions_are_kept_for_a_week(pool: PgPool) {
        let db = SqlDb::test(pool).await;
        let now = Utc::now().naive_utc();
        let cutoff = now - UNVERIFIED_SMS_RETENTION;
        let (before, after) = (cutoff - MINUTE, cutoff + MINUTE);
        insert_sms(&db, "pending-expired", "PENDING", before, None).await;
        insert_sms(&db, "pending-kept", "PENDING", after, None).await;
        insert_sms(&db, "failed-expired", "FAILED", before, Some(before)).await;
        // Created long ago but failed recently: the failure time counts.
        insert_sms(&db, "failed-kept", "FAILED", before, Some(after)).await;

        let deleted = prune_expired_rows(&db, now).await.unwrap();

        assert_eq!(deleted, 2);
        assert_eq!(
            remaining(&db, "sms_verifications", "phone_number_hash").await,
            ["failed-kept", "pending-kept"]
        );
    }

    #[sqlx::test]
    async fn signup_issuer_rows_are_kept_for_the_annual_window(pool: PgPool) {
        let db = SqlDb::test(pool).await;
        let now = Utc::now().naive_utc();
        let cutoff = now - RATE_LIMIT_RETENTION;
        let tables = [
            ("ip_verifications", "ip_address_hash"),
            ("google_verifications", "google_identity_hash"),
            ("apple_verifications", "apple_identity_hash"),
        ];
        for (table, hash_column) in tables {
            for (label, created_at) in [("expired", cutoff - MINUTE), ("kept", cutoff + MINUTE)] {
                sqlx::query(&format!(
                    "INSERT INTO {table} ({hash_column}, created_at) VALUES ($1, $2)"
                ))
                .bind(label)
                .bind(created_at)
                .execute(db.pool())
                .await
                .unwrap();
            }
        }

        let deleted = prune_expired_rows(&db, now).await.unwrap();

        assert_eq!(deleted, 3);
        for (table, hash_column) in tables {
            assert_eq!(
                remaining(&db, table, hash_column).await,
                ["kept"],
                "{table}"
            );
        }
    }

    #[sqlx::test]
    async fn paid_lightning_verifications_are_kept_for_a_week(pool: PgPool) {
        let db = SqlDb::test(pool).await;
        let now = Utc::now().naive_utc();
        let cutoff = now - PAID_LIGHTNING_RETENTION;
        insert_lightning(&db, "a", Some(cutoff - MINUTE)).await;
        insert_lightning(&db, "b", Some(cutoff + MINUTE)).await;
        insert_lightning(&db, "c", None).await;

        let deleted = prune_expired_rows(&db, now).await.unwrap();

        assert_eq!(deleted, 1);
        assert_eq!(
            remaining(&db, "lightning_verifications", "payment_hash").await,
            [payment_hash("b"), payment_hash("c")]
        );
    }

    #[sqlx::test]
    async fn pruner_task_prunes_on_start(pool: PgPool) {
        let db = SqlDb::test(pool).await;
        let long_ago = Utc::now().naive_utc() - TimeDelta::days(1000);
        insert_sms(&db, "expired", "PENDING", long_ago, None).await;

        let pruner = spawn_pruner(db.clone());

        tokio::time::timeout(Duration::from_secs(10), async {
            while !remaining(&db, "sms_verifications", "phone_number_hash")
                .await
                .is_empty()
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the pruner deletes expired rows without waiting for the interval");
        pruner.abort();
    }
}

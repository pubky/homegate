use crate::infrastructure::sql::{DbError, UnifiedExecutor};
#[cfg(test)]
use crate::sms_verification::PhoneNumber;
use chrono::NaiveDateTime;
use sea_query::{Expr, PostgresQueryBuilder, Query, SimpleExpr};
use sea_query_binder::SqlxBinder;
use sqlx::Row;

#[derive(Debug, Clone, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text")]
pub enum VerificationStatus {
    #[sqlx(rename = "PENDING")]
    Pending,
    #[sqlx(rename = "VERIFIED")]
    Verified,
    #[sqlx(rename = "FAILED")]
    Failed,
}

impl VerificationStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            VerificationStatus::Pending => "PENDING",
            VerificationStatus::Verified => "VERIFIED",
            VerificationStatus::Failed => "FAILED",
        }
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
#[allow(dead_code)]
pub struct SmsVerificationEntity {
    pub id: i32,
    pub phone_number_hash: String,
    /// Set while the session is pending, cleared when it is finalised.
    pub prelude_id: Option<String>,
    pub created_at: NaiveDateTime,
    pub finalised_at: Option<NaiveDateTime>,
    pub status: VerificationStatus,
    pub failure_reason: Option<String>,
    pub attempts: i32,
}

#[derive(Clone, Debug)]
pub struct SmsVerificationRepository;

/// Column values that finalise a session.
///
/// The Prelude ID is cleared: it is only needed to find a session while it is
/// pending, and afterwards it would link the row to Prelude's records of the
/// phone number.
fn finalised_values(
    status: VerificationStatus,
    failure_reason: Option<&str>,
) -> Vec<(&'static str, SimpleExpr)> {
    let mut values = vec![
        ("status", status.as_str().into()),
        ("finalised_at", Expr::current_timestamp().into()),
        ("prelude_id", Option::<String>::None.into()),
    ];
    if let Some(failure_reason) = failure_reason {
        values.push(("failure_reason", failure_reason.into()));
    }
    values
}

impl SmsVerificationRepository {
    /// Create a new SMS verification record, superseding any existing PENDING session with different prelude_id
    pub async fn create_verification(
        executor: &mut UnifiedExecutor<'_>,
        phone_number_hash: &str,
        prelude_id: &str,
    ) -> Result<(), DbError> {
        Self::supersede_existing_pending_session_with_different_prelude_id(
            executor,
            phone_number_hash,
            prelude_id,
        )
        .await?;
        if Self::check_session_exists(executor, phone_number_hash, prelude_id).await? {
            tracing::debug!("Verification session already exists (idempotent)");
            return Ok(());
        }

        Self::insert_verification(executor, phone_number_hash, prelude_id).await
    }

    /// Supersede any existing PENDING session which has a different prelude_id
    async fn supersede_existing_pending_session_with_different_prelude_id(
        executor: &mut UnifiedExecutor<'_>,
        phone_number_hash: &str,
        prelude_id: &str,
    ) -> Result<(), DbError> {
        let statement = Query::select()
            .column("prelude_id")
            .from("sms_verifications")
            .and_where(Expr::col("phone_number_hash").eq(phone_number_hash))
            .and_where(Expr::col("status").eq(VerificationStatus::Pending.as_str()))
            .and_where(Expr::col("prelude_id").ne(prelude_id))
            .to_owned();

        let (query, values) = statement.build_sqlx(PostgresQueryBuilder);
        let row_result = sqlx::query_with(&query, values)
            .fetch_optional(executor.get_con().await?)
            .await
            .map_err(DbError::from)?;

        // If found, mark as superseded
        if let Some(row) = row_result {
            let old_prelude_id: String = row.try_get("prelude_id").map_err(DbError::from)?;
            tracing::info!("Superseding old verification session");

            let update_statement = Query::update()
                .table("sms_verifications")
                .values(finalised_values(
                    VerificationStatus::Failed,
                    Some("superseded_by_new_session"),
                ))
                .and_where(Expr::col("prelude_id").eq(old_prelude_id))
                .and_where(Expr::col("status").eq(VerificationStatus::Pending.as_str()))
                .to_owned();

            let (query, values) = update_statement.build_sqlx(PostgresQueryBuilder);
            sqlx::query_with(&query, values)
                .execute(executor.get_con().await?)
                .await?;
        }
        Ok(())
    }

    /// Check if a PENDING session with the same phone_number_hash and prelude_id already exists
    async fn check_session_exists(
        executor: &mut UnifiedExecutor<'_>,
        phone_number_hash: &str,
        prelude_id: &str,
    ) -> Result<bool, DbError> {
        let statement = Query::select()
            .expr(Expr::value(1))
            .from("sms_verifications")
            .and_where(Expr::col("phone_number_hash").eq(phone_number_hash))
            .and_where(Expr::col("prelude_id").eq(prelude_id))
            .and_where(Expr::col("status").eq(VerificationStatus::Pending.as_str()))
            .to_owned();

        let (query, values) = statement.build_sqlx(PostgresQueryBuilder);
        let row_result = sqlx::query_with(&query, values)
            .fetch_optional(executor.get_con().await?)
            .await
            .map_err(DbError::from)?;

        Ok(row_result.is_some())
    }

    /// Insert a new verification record
    async fn insert_verification(
        executor: &mut UnifiedExecutor<'_>,
        phone_number_hash: &str,
        prelude_id: &str,
    ) -> Result<(), DbError> {
        let statement = Query::insert()
            .into_table("sms_verifications")
            .columns(["phone_number_hash", "prelude_id"])
            .values([phone_number_hash.into(), prelude_id.into()])
            .expect("Failed to build insert query")
            .to_owned();

        let (query, values) = statement.build_sqlx(PostgresQueryBuilder);
        sqlx::query_with(&query, values)
            .execute(executor.get_con().await?)
            .await
            .map_err(DbError::from)?;

        Ok(())
    }

    /// Count VERIFIED sessions within a time window
    pub async fn count_verified_sessions_since(
        executor: &mut UnifiedExecutor<'_>,
        phone_number_hash: &str,
        since: NaiveDateTime,
    ) -> Result<i64, DbError> {
        let statement = Query::select()
            .expr(Expr::col("id").count())
            .from("sms_verifications")
            .and_where(Expr::col("phone_number_hash").eq(phone_number_hash))
            .and_where(Expr::col("status").eq(VerificationStatus::Verified.as_str()))
            .and_where(Expr::col("finalised_at").gte(since))
            .to_owned();

        let (query, values) = statement.build_sqlx(PostgresQueryBuilder);
        let row = sqlx::query_with(&query, values)
            .fetch_one(executor.get_con().await?)
            .await
            .map_err(DbError::from)?;
        let count: i64 = row.try_get(0).map_err(DbError::from)?;
        Ok(count)
    }

    pub async fn count_verified_sessions_in_last_days(
        executor: &mut UnifiedExecutor<'_>,
        phone_number_hash: &str,
        days: i64,
    ) -> Result<i64, DbError> {
        let now = chrono::Utc::now().naive_utc();
        let since = now - chrono::Duration::days(days);
        SmsVerificationRepository::count_verified_sessions_since(executor, phone_number_hash, since)
            .await
    }

    /// Error if no active (pending) verification session exists for a phone number.
    pub async fn err_if_no_active_verification(
        executor: &mut UnifiedExecutor<'_>,
        phone_number_hash: &str,
    ) -> Result<(), DbError> {
        let statement = Query::select()
            .expr(Expr::value(1))
            .from("sms_verifications")
            .and_where(Expr::col("phone_number_hash").eq(phone_number_hash))
            .and_where(Expr::col("status").eq(VerificationStatus::Pending.as_str()))
            .to_owned();

        let (query, values) = statement.build_sqlx(PostgresQueryBuilder);
        let row_result = sqlx::query_with(&query, values)
            .fetch_optional(executor.get_con().await?)
            .await
            .map_err(DbError::from)?;

        match row_result {
            Some(_) => Ok(()),
            None => Err(DbError::NotFound(phone_number_hash.to_string())),
        }
    }

    /// Increment attempts for the active session and return the new count.
    pub async fn increment_attempts(
        executor: &mut UnifiedExecutor<'_>,
        phone_number_hash: &str,
    ) -> Result<i32, DbError> {
        let update_statement = Query::update()
            .table("sms_verifications")
            .value("attempts", Expr::col("attempts").add(1))
            .and_where(Expr::col("phone_number_hash").eq(phone_number_hash))
            .and_where(Expr::col("status").eq(VerificationStatus::Pending.as_str()))
            .returning(Query::returning().column("attempts"))
            .to_owned();

        let (query, values) = update_statement.build_sqlx(PostgresQueryBuilder);
        let row = sqlx::query_with(&query, values)
            .fetch_one(executor.get_con().await?)
            .await
            .map_err(DbError::from)?;

        let attempts: i32 = row.try_get("attempts").map_err(DbError::from)?;
        Ok(attempts)
    }

    /// Mark a pending session as verified. The signup code issued for it is
    /// not stored: it would link the phone number hash to the account that
    /// redeems it.
    pub async fn mark_verified(
        executor: &mut UnifiedExecutor<'_>,
        prelude_id: &str,
    ) -> Result<(), DbError> {
        let update_statement = Query::update()
            .table("sms_verifications")
            .values(finalised_values(VerificationStatus::Verified, None))
            .and_where(Expr::col("prelude_id").eq(prelude_id))
            .and_where(Expr::col("status").eq(VerificationStatus::Pending.as_str())) // Safety: only update if pending
            .to_owned();

        let (query, values) = update_statement.build_sqlx(PostgresQueryBuilder);
        let result = sqlx::query_with(&query, values)
            .execute(executor.get_con().await?)
            .await?;

        if result.rows_affected() == 0 {
            return Err(DbError::NotFound(prelude_id.to_string()));
        }

        Ok(())
    }

    pub async fn mark_failed(
        executor: &mut UnifiedExecutor<'_>,
        prelude_id: &str,
        failure_reason: &str,
    ) -> Result<(), DbError> {
        let update_statement = Query::update()
            .table("sms_verifications")
            .values(finalised_values(
                VerificationStatus::Failed,
                Some(failure_reason),
            ))
            .and_where(Expr::col("prelude_id").eq(prelude_id))
            .and_where(Expr::col("status").eq(VerificationStatus::Pending.as_str())) // Safety: only update if pending
            .to_owned();

        let (query, values) = update_statement.build_sqlx(PostgresQueryBuilder);
        let result = sqlx::query_with(&query, values)
            .execute(executor.get_con().await?)
            .await?;

        if result.rows_affected() == 0 {
            return Err(DbError::NotFound(prelude_id.to_string()));
        }

        Ok(())
    }

    /// Mark all PENDING verification as FAILED by phone number (fallback when prelude_id doesn't match)
    pub async fn mark_all_pending_verification_as_failed(
        executor: &mut UnifiedExecutor<'_>,
        phone_number_hash: &str,
        failure_reason: &str,
    ) -> Result<(), DbError> {
        let update_statement = Query::update()
            .table("sms_verifications")
            .values(finalised_values(
                VerificationStatus::Failed,
                Some(failure_reason),
            ))
            .and_where(Expr::col("phone_number_hash").eq(phone_number_hash))
            .and_where(Expr::col("status").eq(VerificationStatus::Pending.as_str()))
            .to_owned();

        let (query, values) = update_statement.build_sqlx(PostgresQueryBuilder);
        let result = sqlx::query_with(&query, values)
            .execute(executor.get_con().await?)
            .await?;

        if result.rows_affected() == 0 {
            return Err(DbError::NotFound(phone_number_hash.to_string()));
        }

        Ok(())
    }

    /// Fetch a verification record by phone number (for testing/inspection)
    #[cfg(test)]
    pub async fn get_by_phone_number(
        executor: &mut UnifiedExecutor<'_>,
        phone_number: &PhoneNumber,
        hasher: &crate::shared::HasherArgon2id,
    ) -> Result<SmsVerificationEntity, DbError> {
        let hashed_phone = hasher
            .hash(phone_number.as_str())
            .await
            .expect("test hasher has free slots");

        let statement = Query::select()
            .columns([
                "id",
                "phone_number_hash",
                "prelude_id",
                "created_at",
                "finalised_at",
                "status",
                "failure_reason",
                "attempts",
            ])
            .from("sms_verifications")
            .and_where(Expr::col("phone_number_hash").eq(hashed_phone.as_str()))
            .to_owned();

        let (query, values) = statement.build_sqlx(PostgresQueryBuilder);
        sqlx::query_as_with(&query, values)
            .fetch_one(executor.get_con().await?)
            .await
            .map_err(DbError::from)
    }

    /// Fetch a verification record by prelude_id (for testing/inspection)
    #[cfg(test)]
    pub async fn get_by_prelude_id(
        executor: &mut UnifiedExecutor<'_>,
        prelude_id: &str,
    ) -> Result<SmsVerificationEntity, DbError> {
        let statement = Query::select()
            .columns([
                "id",
                "phone_number_hash",
                "prelude_id",
                "created_at",
                "finalised_at",
                "status",
                "failure_reason",
                "attempts",
            ])
            .from("sms_verifications")
            .and_where(Expr::col("prelude_id").eq(prelude_id))
            .to_owned();

        let (query, values) = statement.build_sqlx(PostgresQueryBuilder);
        sqlx::query_as_with(&query, values)
            .fetch_one(executor.get_con().await?)
            .await
            .map_err(DbError::from)
    }
}

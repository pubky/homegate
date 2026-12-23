use async_trait::async_trait;
use sqlx::Transaction;

use crate::infrastructure::sql::MigrationTrait;

/// Removes what linked a verification to a homeserver account and to Prelude.
///
/// A signup code is the key of the homeserver's `signup_codes` row, which names
/// the user who redeemed it. Stored next to an identity hash it tied that
/// identity to a public key for as long as the row existed. Only Lightning
/// verification reads the code back (the client polls for it), so every other
/// table loses the column. `data_retention` deletes the Lightning rows.
///
/// `DROP COLUMN` leaves the old values in the stored rows until each row is
/// next written, so the rows of the three tables that are never updated are
/// rewritten here. The dead row versions go with the next vacuum.
///
/// The Prelude ID of an SMS session linked the row to Prelude's records of the
/// phone number. It is only needed to find a session while it is pending, so it
/// becomes nullable and is cleared for every finalised session.
pub struct M20261223UnlinkVerifications;

#[async_trait]
impl MigrationTrait for M20261223UnlinkVerifications {
    async fn up(&self, tx: &mut Transaction<'static, sqlx::Postgres>) -> anyhow::Result<()> {
        sqlx::query("ALTER TABLE sms_verifications DROP COLUMN signup_code")
            .execute(&mut **tx)
            .await?;
        for table in [
            "ip_verifications",
            "google_verifications",
            "apple_verifications",
        ] {
            sqlx::query(&format!("ALTER TABLE {table} DROP COLUMN signup_code"))
                .execute(&mut **tx)
                .await?;
            sqlx::query(&format!("UPDATE {table} SET created_at = created_at"))
                .execute(&mut **tx)
                .await?;
        }

        sqlx::query("ALTER TABLE sms_verifications ALTER COLUMN prelude_id DROP NOT NULL")
            .execute(&mut **tx)
            .await?;
        sqlx::query("UPDATE sms_verifications SET prelude_id = NULL WHERE status <> 'PENDING'")
            .execute(&mut **tx)
            .await?;

        Ok(())
    }

    fn name(&self) -> &str {
        "m20261223_unlink_verifications"
    }
}

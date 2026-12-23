use sea_query::{ColumnDef, Expr, PostgresQueryBuilder, Query, SimpleExpr, Table};
use sea_query_binder::SqlxBinder;
use sqlx::{Row, Transaction};

use crate::infrastructure::sql::{
    MigrationTrait, SqlDb,
    migrations::{
        m20251201_create_sms_verifications::M20251201CreateSmsVerifications,
        m20251216_create_ln_verification::M20251216CreateLnVerification,
        m20260120_add_validation_attempts::M20260120AddValidationAttempts,
        m20260324_create_ip_verifications::M20260324CreateIpVerifications,
        m20260630_create_google_verifications::M20260630CreateGoogleVerifications,
        m20261105_create_apple_verifications::M20261105CreateAppleVerifications,
        m20261223_unlink_verifications::M20261223UnlinkVerifications,
    },
};

/// The name of the migration table to keep track of which migrations have been applied.
const MIGRATION_TABLE: &str = "migrations";

/// Migrator is responsible for running migrations on the database.
pub struct Migrator<'a> {
    db: &'a SqlDb,
}

impl<'a> Migrator<'a> {
    /// Creates a new migrator.
    /// db: The database connection to use.
    pub fn new(db: &'a SqlDb) -> Self {
        Self { db }
    }

    /// Returns a list of migrations to run.
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        // Add new migrations here. They run from top to bottom.
        vec![
            Box::new(M20251201CreateSmsVerifications),
            Box::new(M20251216CreateLnVerification),
            Box::new(M20260120AddValidationAttempts),
            Box::new(M20260324CreateIpVerifications),
            Box::new(M20260630CreateGoogleVerifications),
            Box::new(M20261105CreateAppleVerifications),
            Box::new(M20261223UnlinkVerifications),
        ]
    }

    /// Runs all migrations that are not yet applied.
    /// This is a convenience method that creates a new migrator and runs migrations.
    pub async fn run(db: &'a SqlDb) -> anyhow::Result<()> {
        let migrator = Self::new(db);
        migrator.run_all().await
    }

    /// Runs all migrations that are not yet applied.
    pub async fn run_all(&self) -> anyhow::Result<()> {
        self.run_migrations(Self::migrations()).await
    }

    /// Runs a specific list of migrations.
    pub async fn run_migrations(
        &self,
        migrations: Vec<Box<dyn MigrationTrait>>,
    ) -> anyhow::Result<()> {
        self.create_migration_table()
            .await
            .map_err(|e| e.context("Failed to create migration table"))?;
        let already_applied_migrations = self
            .get_applied_migrations()
            .await
            .map_err(|e| e.context("Failed to get applied migrations"))?;
        let migrations_to_run = migrations
            .into_iter()
            .filter(|m| !already_applied_migrations.contains(&m.name().to_string()))
            .collect::<Vec<_>>();

        for migration in migrations_to_run {
            self.run_migration(&*migration)
                .await
                .map_err(|e| e.context(format!("Failed to run migration {}", migration.name())))?;
        }
        Ok(())
    }

    /// Runs a single migration.
    async fn run_migration(&self, migration: &dyn MigrationTrait) -> anyhow::Result<()> {
        tracing::info!("Running migration {}", migration.name());
        let mut tx = self.db.pool().begin().await?;
        // Execute the migration
        let result: Result<(), anyhow::Error> = {
            migration.up(&mut tx).await?;
            self.mark_migration_as_done(&mut tx, migration.name())
                .await
                .map_err(|e| e.context("Failed to mark migration as done".to_string()))?;
            Ok(())
        };

        // Depending on the result, commit or rollback the transaction
        match result {
            Ok(_) => {
                tx.commit().await?;
                tracing::info!("Migration {} applied successfully", migration.name());
            }
            Err(e) => {
                tracing::error!("Failed to run migration {}: {}", migration.name(), e);
                tx.rollback().await?;
            }
        }
        Ok(())
    }

    /// Creates the migration table if it doesn't exist.
    /// This table keeps track of which migrations have been applied.
    async fn create_migration_table(&self) -> anyhow::Result<()> {
        let statement = Table::create()
            .table(MIGRATION_TABLE)
            .if_not_exists()
            .col(
                ColumnDef::new("id")
                    .integer()
                    .primary_key()
                    .auto_increment()
                    .not_null(),
            )
            .col(ColumnDef::new("name").string().not_null().unique_key())
            .col(
                ColumnDef::new("created_at")
                    .timestamp()
                    .not_null()
                    .default(Expr::current_timestamp()),
            )
            .to_owned();
        let query = statement.build(PostgresQueryBuilder);
        sqlx::query(query.as_str()).execute(self.db.pool()).await?;
        Ok(())
    }

    /// Returns a list of migrations that have already run.
    async fn get_applied_migrations(&self) -> anyhow::Result<Vec<String>> {
        let statement = Query::select()
            .column("name")
            .from(MIGRATION_TABLE)
            .to_owned();
        let (query, _) = statement.build_sqlx(PostgresQueryBuilder);

        let rows = sqlx::query(&query).fetch_all(self.db.pool()).await?;

        let migration_names: Vec<String> = rows
            .iter()
            .map(|row| row.try_get::<String, _>("name").unwrap_or_default())
            .collect();

        Ok(migration_names)
    }

    /// Marks a migration as done.
    /// This is done by inserting a row into the migrations table with the migration name.
    pub async fn mark_migration_as_done(
        &self,
        tx: &mut Transaction<'static, sqlx::Postgres>,
        migration_name: &str,
    ) -> anyhow::Result<()> {
        let statement = Query::insert()
            .into_table(MIGRATION_TABLE)
            .columns(["name"])
            .values([SimpleExpr::Value(migration_name.into())])?
            .to_owned();
        let (query, values) = statement.build_sqlx(PostgresQueryBuilder);

        sqlx::query_with(&query, values).execute(&mut **tx).await?;
        Ok(())
    }

    /// Checks if a migration is needed.
    /// This is done by checking if the migration name is in the migrations table.
    #[allow(dead_code)]
    pub async fn has_migration_already_been_applied(
        &self,
        migration_name: &str,
    ) -> anyhow::Result<bool> {
        let already_applied_migrations = self.get_applied_migrations().await?;
        Ok(already_applied_migrations.contains(&migration_name.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::*;

    #[sqlx::test]
    async fn test_create_table(pool: PgPool) {
        let db = SqlDb::test_without_migrations(pool).await;
        let migrator = Migrator::new(&db);
        migrator.create_migration_table().await.unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        migrator
            .mark_migration_as_done(&mut tx, "test_migration")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let applied_migrations = migrator.get_applied_migrations().await.unwrap();
        assert_eq!(applied_migrations, vec!["test_migration"]);
    }

    #[sqlx::test]
    async fn test_run_successful(pool: PgPool) {
        struct TestMigration;
        #[async_trait::async_trait]
        impl MigrationTrait for TestMigration {
            fn name(&self) -> &str {
                "test_migration"
            }

            async fn up(
                &self,
                tx: &mut Transaction<'static, sqlx::Postgres>,
            ) -> anyhow::Result<()> {
                let statement = Table::create()
                    .table("test_table")
                    .if_not_exists()
                    .col(
                        ColumnDef::new("id")
                            .integer()
                            .primary_key()
                            .auto_increment()
                            .not_null(),
                    )
                    .to_owned();
                let query = statement.build(PostgresQueryBuilder);
                sqlx::query(query.as_str()).execute(&mut **tx).await?;
                Ok(())
            }
        }

        let db = SqlDb::test_without_migrations(pool).await;
        let migrator = Migrator::new(&db);
        migrator
            .run_migrations(vec![Box::new(TestMigration)])
            .await
            .unwrap();
        let applied_migrations = migrator.get_applied_migrations().await.unwrap();
        assert_eq!(applied_migrations, vec!["test_migration"]);

        sqlx::query(
            "SELECT FROM pg_tables WHERE schemaname = 'public' AND tablename='test_table';",
        )
        .fetch_one(db.pool())
        .await
        .expect("Table should exist");
    }

    #[sqlx::test]
    async fn test_run_failed_rollback(pool: PgPool) {
        struct TestMigration;
        #[async_trait::async_trait]
        impl MigrationTrait for TestMigration {
            fn name(&self) -> &str {
                "test_migration"
            }

            async fn up(
                &self,
                tx: &mut Transaction<'static, sqlx::Postgres>,
            ) -> anyhow::Result<()> {
                // Create table
                let statement = Table::create()
                    .table("test_table")
                    .if_not_exists()
                    .col(
                        ColumnDef::new("id")
                            .integer()
                            .primary_key()
                            .auto_increment()
                            .not_null(),
                    )
                    .to_owned();
                let query = statement.build(PostgresQueryBuilder);
                sqlx::query(query.as_str()).execute(&mut **tx).await?;
                // Fail after the table is created
                anyhow::bail!("test error");
            }
        }

        let db = SqlDb::test_without_migrations(pool).await;
        let migrator = Migrator::new(&db);
        migrator
            .run_migrations(vec![Box::new(TestMigration)])
            .await
            .expect_err("Migration should fail");
        let applied_migrations = migrator.get_applied_migrations().await.unwrap();
        assert!(applied_migrations.is_empty());

        let result =
            sqlx::query("SELECT name FROM sqlite_master WHERE type='table' AND name='test_table';")
                .fetch_one(db.pool())
                .await;
        assert!(result.is_err(), "Table should not exist");
    }

    #[sqlx::test]
    async fn test_unlink_verifications_clears_existing_rows(pool: PgPool) {
        let db = SqlDb::test_without_migrations(pool).await;
        let migrator = Migrator::new(&db);
        let mut earlier_migrations = Migrator::migrations();
        let unlink = earlier_migrations.pop().unwrap();
        assert_eq!(unlink.name(), "m20261223_unlink_verifications");
        migrator.run_migrations(earlier_migrations).await.unwrap();
        for (status, prelude_id) in [
            ("PENDING", "pending-id"),
            ("VERIFIED", "verified-id"),
            ("FAILED", "failed-id"),
        ] {
            sqlx::query(
                "INSERT INTO sms_verifications (phone_number_hash, prelude_id, status, signup_code) \
                 VALUES ('phone-hash', $1, $2, 'code')",
            )
            .bind(prelude_id)
            .bind(status)
            .execute(db.pool())
            .await
            .unwrap();
        }
        let issuer_tables = [
            ("ip_verifications", "ip_address_hash"),
            ("google_verifications", "google_identity_hash"),
            ("apple_verifications", "apple_identity_hash"),
        ];
        for (table, hash_column) in issuer_tables {
            sqlx::query(&format!(
                "INSERT INTO {table} ({hash_column}, signup_code) VALUES ('hash', 'code')"
            ))
            .execute(db.pool())
            .await
            .unwrap();
        }

        migrator.run_all().await.unwrap();

        let signup_code_columns: Vec<String> = sqlx::query_scalar(
            "SELECT table_name::text FROM information_schema.columns \
             WHERE table_schema = 'public' AND column_name = 'signup_code'",
        )
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert_eq!(signup_code_columns, ["lightning_verifications"]);
        let prelude_ids: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT status, prelude_id FROM sms_verifications ORDER BY status")
                .fetch_all(db.pool())
                .await
                .unwrap();
        assert_eq!(
            prelude_ids,
            [
                ("FAILED".to_string(), None),
                ("PENDING".to_string(), Some("pending-id".to_string())),
                ("VERIFIED".to_string(), None),
            ]
        );
        // The rate limits still see the rows.
        for (table, _) in issuer_tables {
            let rows: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
                .fetch_one(db.pool())
                .await
                .unwrap();
            assert_eq!(rows, 1, "{table}");
        }
    }

    #[sqlx::test]
    async fn test_run_migration_twice(pool: PgPool) {
        struct TestMigration;
        #[async_trait::async_trait]
        impl MigrationTrait for TestMigration {
            fn name(&self) -> &str {
                "test_migration"
            }

            async fn up(
                &self,
                _tx: &mut Transaction<'static, sqlx::Postgres>,
            ) -> anyhow::Result<()> {
                Ok(())
            }
        }

        let db = SqlDb::test_without_migrations(pool).await;
        let migrator = Migrator::new(&db);
        migrator.create_migration_table().await.unwrap();
        // Mark the migration as done
        migrator
            .run_migration(&TestMigration)
            .await
            .expect("Should work as usual");
        // Try to forcefully run it again
        migrator
            .run_migration(&TestMigration)
            .await
            .expect_err("Should fail because it was already run (unique constraint)");
        let applied_migrations = migrator.get_applied_migrations().await.unwrap();
        assert_eq!(
            applied_migrations.len(),
            1,
            "Migration should only be run once"
        );
    }
}

//! Applies or checks the embedded migrations. Request pools use short timeouts,
//! so schema changes run on a dedicated connection instead.
use crate::MIGRATOR;
use sqlx::{ConnectOptions, Connection, PgPool, migrate::Migrator, postgres::PgConnectOptions};
use std::collections::HashMap;

type SchemaError = Box<dyn std::error::Error + Send + Sync>;

/// Apply pending migrations. A database that is ahead of this binary is accepted
/// so the previous release can restart after a rollback. That is only safe while
/// migrations stay backward compatible with the release before them.
pub async fn apply(options: &PgConnectOptions) -> Result<(), SchemaError> {
    let mut connection = options.connect().await?;
    // Index builds can take minutes. A lock wait must still give up, because
    // queued DDL blocks every later reader of the same table.
    sqlx::raw_sql("SET statement_timeout = 0; SET lock_timeout = '30s'")
        .execute(&mut connection)
        .await?;
    let migrator = Migrator {
        migrations: MIGRATOR.migrations.clone(),
        ignore_missing: true,
        ..Migrator::DEFAULT
    };
    migrator.run_direct(&mut connection).await?;
    connection.close().await?;
    Ok(())
}

/// Refuse to start on a database missing any of this binary's migrations.
pub async fn verify(pool: &PgPool) -> Result<(), SchemaError> {
    let tracked: bool = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
        .fetch_one(pool)
        .await?;
    let applied: HashMap<i64, Vec<u8>> = if tracked {
        sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations WHERE success")
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect()
    } else {
        HashMap::new()
    };
    for migration in MIGRATOR.iter() {
        match applied.get(&migration.version) {
            None => {
                return Err(format!(
                    "database is missing migration {}; run `railway-api migrate` first",
                    migration.version
                )
                .into());
            }
            Some(checksum) if checksum[..] != migration.checksum[..] => {
                return Err(format!("migration {} has changed", migration.version).into());
            }
            Some(_) => {}
        }
    }
    Ok(())
}

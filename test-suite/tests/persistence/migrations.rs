//! `run_migrations` against PostgreSQL: a fresh database and the shared
//! test database (already migrated) end with the same schema, and running
//! it again changes nothing.
//!
//! Requires PG at DATABASE_URL (defaults to
//! postgres://user:password@localhost:5432/mydb). Skips when PG is
//! unreachable.

use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

fn base_url() -> String {
    std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string())
}

/// (table, column, type, nullable, default) for every column of the
/// public schema, sorted.
async fn schema(pg: &PgPool) -> Vec<(String, String, String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT table_name::text, column_name::text, data_type::text, is_nullable::text,
                column_default::text
           FROM information_schema.columns
          WHERE table_schema = 'public'
          ORDER BY 1, 2",
    )
    .fetch_all(pg)
    .await
    .expect("read schema")
}

async fn migration_names(pg: &PgPool) -> Vec<String> {
    sqlx::query_scalar("SELECT version FROM _schema_migrations ORDER BY version")
        .fetch_all(pg)
        .await
        .expect("read migrations")
}

/// Drops the scratch database however the test ends (FORCE closes the
/// test's own connection if an assertion panicked with it open).
struct DropDatabase(String);

impl Drop for DropDatabase {
    fn drop(&mut self) {
        let name = self.0.clone();
        // Own thread and runtime: drop may run inside the test's runtime.
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async {
                if let Ok(admin) = PgPoolOptions::new().max_connections(1).connect(&base_url()).await {
                    let _ = sqlx::query(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
                        .execute(&admin)
                        .await;
                }
            });
        })
        .join();
    }
}

#[tokio::test]
async fn fresh_and_migrated_databases_end_with_the_same_schema() {
    let Ok(admin) = PgPoolOptions::new().max_connections(1).connect(&base_url()).await else {
        eprintln!("skip: no PG");
        return;
    };
    // The shared database: migrated before, as a deployment at 038 is.
    lightning_infra::db::run_migrations(&admin).await.expect("migrate shared db");

    let name = format!("migrations_test_{}", std::process::id());
    sqlx::query(&format!("DROP DATABASE IF EXISTS {name}")).execute(&admin).await.unwrap();
    sqlx::query(&format!("CREATE DATABASE {name}")).execute(&admin).await.unwrap();
    let _drop_database = DropDatabase(name.clone());
    let fresh_url = match base_url().rsplit_once('/') {
        Some((server, _)) => format!("{server}/{name}"),
        None => panic!("DATABASE_URL has no database name"),
    };
    let fresh = PgPoolOptions::new().max_connections(1).connect(&fresh_url).await.unwrap();

    lightning_infra::db::run_migrations(&fresh).await.expect("migrate empty db");
    // The single pooled connection ran every migration: no session
    // setting a migration made may outlive it.
    let lock_timeout: String = sqlx::query_scalar("SHOW lock_timeout").fetch_one(&fresh).await.unwrap();
    assert_eq!(lock_timeout, "0", "a migration left lock_timeout set");
    let first = schema(&fresh).await;
    lightning_infra::db::run_migrations(&fresh).await.expect("migrate again");
    assert_eq!(schema(&fresh).await, first, "second run changed the schema");

    assert_eq!(schema(&admin).await, first, "migrated and fresh schemas differ");
    assert_eq!(migration_names(&admin).await, migration_names(&fresh).await);

    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../migrations");
    let mut files: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| {
            let path = e.unwrap().path();
            (path.extension()? == "sql").then(|| path.file_stem()?.to_str().map(String::from))?
        })
        .collect();
    files.sort();
    assert_eq!(migration_names(&fresh).await, files, "every file applied, nothing else");
    fresh.close().await;
}

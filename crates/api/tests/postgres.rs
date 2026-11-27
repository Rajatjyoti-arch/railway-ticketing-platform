//! Opt-in check for the local development database; no schema is modified.

#[tokio::test]
#[ignore = "requires DATABASE_URL and a running PostgreSQL instance"]
async fn postgres_connectivity() {
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let pool = sqlx::PgPool::connect(&database_url)
        .await
        .expect("failed to connect to PostgreSQL");
    let value: i32 = sqlx::query_scalar("SELECT 1")
        .fetch_one(&pool)
        .await
        .expect("database query failed");
    assert_eq!(value, 1);
}

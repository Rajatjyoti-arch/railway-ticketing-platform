use railway_api::{MIGRATOR, http, reservation::Reservations};
use sqlx::postgres::PgPoolOptions;
use std::{net::SocketAddr, time::Duration};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "railway_api=info".into()),
        )
        .with_writer(std::io::stderr)
        .json()
        .init();
    let database_url = std::env::var("DATABASE_URL")?;
    let pool = PgPoolOptions::new()
        .max_connections(12)
        .acquire_timeout(Duration::from_secs(3))
        .after_connect(|connection, _| {
            Box::pin(async move {
                sqlx::query("SET statement_timeout = '5s'")
                    .execute(&mut *connection)
                    .await?;
                sqlx::query("SET lock_timeout = '2s'")
                    .execute(connection)
                    .await?;
                Ok(())
            })
        })
        .connect(&database_url)
        .await?;
    MIGRATOR.run(&pool).await?;
    let args: Vec<_> = std::env::args().skip(1).collect();
    if let [command, owner] = &args[..]
        && command == "issue-session"
    {
        println!(
            "{}",
            railway_api::sessions::issue(&pool, owner.parse()?).await?
        );
        return Ok(());
    }
    if !args.is_empty() {
        return Err("usage: railway-api [issue-session OWNER_UUID]".into());
    }
    let webhook_key = std::env::var("MOCK_WEBHOOK_KEY")
        .ok()
        .map(String::into_bytes);
    if webhook_key.as_ref().is_some_and(|key| key.len() < 32) {
        return Err("MOCK_WEBHOOK_KEY requires at least 32 bytes".into());
    }
    let decline = match std::env::var("MOCK_PAYMENT_OUTCOME").as_deref() {
        Ok("decline") => true,
        Ok("capture") | Err(std::env::VarError::NotPresent) => false,
        _ => return Err("MOCK_PAYMENT_OUTCOME must be capture or decline".into()),
    };
    let service = Reservations::new(pool.clone(), 120).expect("valid configured hold lifetime");
    let sweeper = service.clone();
    let expiry = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            match sweeper.expire_due().await {
                Ok(count) if count > 0 => tracing::info!(count, "holds expired"),
                Err(error) => tracing::error!(?error, "expiry pass failed"),
                _ => {}
            }
        }
    });
    let payments = service.clone();
    let worker = tokio::spawn(async move {
        loop {
            if let Err(error) = payments.payment_tick(decline).await {
                tracing::error!(?error, "payment reconciliation failed");
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
    let address = SocketAddr::from(([127, 0, 0, 1], 8080));
    let listener = tokio::net::TcpListener::bind(address).await?;
    tracing::info!(%address, "local checkout API listening");
    let result = axum::serve(listener, http::router(service, webhook_key))
        .with_graceful_shutdown(shutdown())
        .await;
    worker.abort();
    let _ = worker.await;
    expiry.abort();
    let _ = expiry.await;
    pool.close().await;
    result?;
    Ok(())
}

async fn shutdown() {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

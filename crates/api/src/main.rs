mod demo;
use railway_api::{
    availability::{self, AvailabilityCache},
    events::{Projector, Relay, WorkerError},
    http,
    payment_provider::{MockProvider, Provider},
    reservation::Reservations,
    schema,
    traffic::{AddressSource, TrustedProxy},
};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::{net::SocketAddr, time::Duration};

#[tokio::main]
async fn main() -> Result<(), WorkerError> {
    let _telemetry = railway_api::telemetry::Telemetry::init()?;
    let args: Vec<_> = std::env::args().skip(1).collect();
    let topic = std::env::var("KAFKA_TOPIC").unwrap_or_else(|_| "railway.booking.v1".into());
    if args == ["project-availability"] {
        let cache = AvailabilityCache::new(&std::env::var("REDIS_URL")?)?;
        let group =
            std::env::var("KAFKA_GROUP").unwrap_or_else(|_| "railway-availability-v1".into());
        let brokers = std::env::var("KAFKA_BROKERS")?;
        let dead_letter_topic = std::env::var("KAFKA_DEAD_LETTER_TOPIC").ok();
        let consume = async {
            loop {
                let projector = Projector::new(
                    &brokers,
                    &topic,
                    &group,
                    cache.clone(),
                    dead_letter_topic.as_deref(),
                )?;
                if let Err(error) = projector.run().await {
                    tracing::error!(%error, "projection interrupted; resuming from committed offsets");
                }
                drop(projector);
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        };
        return tokio::select! { result = consume => result, _ = shutdown() => Ok(()) };
    }
    // Without a URL, use PGHOST, PGUSER, PGPASSWORD and the other standard variables,
    // so a stored password never has to be pasted into an address.
    let database: PgConnectOptions = match std::env::var("DATABASE_URL") {
        Ok(url) => url.parse()?,
        Err(_) if std::env::var_os("PGHOST").is_some() => PgConnectOptions::new(),
        Err(_) => return Err("set DATABASE_URL, or PGHOST and its related variables".into()),
    };
    if args == ["migrate"] {
        return schema::apply(&database).await;
    }
    // Deployments apply schema changes once with `migrate`. Local runs stay one step.
    let auto_migrate = match std::env::var("AUTO_MIGRATE").as_deref() {
        Ok("true") | Err(std::env::VarError::NotPresent) => true,
        Ok("false") => false,
        _ => return Err("AUTO_MIGRATE must be true or false".into()),
    };
    let sandbox = args == ["demo"];
    if sandbox {
        let address: SocketAddr = std::env::var("BIND_ADDR")
            .unwrap_or_else(|_| "127.0.0.1:8080".into())
            .parse()?;
        demo::validate(address, &database)?;
    }
    // Only the long-running API server (and the local demo) take the configured
    // pool size. One-off commands and the publish-outbox relay keep a fixed 12,
    // so the relay cannot exceed its documented connection budget.
    let pool_size = if args.is_empty() || sandbox {
        railway_api::settings::database_pool_size()?
    } else {
        12
    };
    let pool = database_pool(pool_size)
        .connect_with(database.clone())
        .await?;
    if auto_migrate {
        schema::apply(&database).await?;
    } else {
        schema::verify(&pool).await?;
    }
    if args == ["publish-outbox"] {
        let relay = Relay::new(pool, &std::env::var("KAFKA_BROKERS")?, topic)?;
        let publish = async {
            loop {
                if let Err(error) = relay.run().await {
                    tracing::error!(%error, "outbox publication interrupted; retrying");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        };
        return tokio::select! { result = publish => result, _ = shutdown() => Ok(()) };
    }
    if let [command, owner] = &args[..]
        && command == "issue-session"
    {
        println!(
            "{}",
            railway_api::sessions::issue(&pool, owner.parse()?).await?
        );
        return Ok(());
    }
    if let [command, run, rate, capacity, opening @ ..] = &args[..]
        && command == "enable-sale"
        && opening.len() <= 1
    {
        let opens_at = opening.first().map(|time| time.parse()).transpose()?;
        railway_api::admission::configure(
            &pool,
            run.parse()?,
            rate.parse()?,
            capacity.parse()?,
            opens_at,
        )
        .await
        .map_err(|e| format!("sale configuration failed: {e:?}"))?;
        return Ok(());
    }
    if let [command, owner] = &args[..]
        && command == "allow-tatkal"
    {
        railway_api::quota::allow(&pool, owner.parse()?)
            .await
            .map_err(|error| format!("Tatkal eligibility failed: {error:?}"))?;
        return Ok(());
    }
    if let [command, email] = &args[..]
        && (command == "revoke-admin" || command == "release-email")
    {
        let result = if command == "revoke-admin" {
            railway_api::accounts::revoke_admin(&pool, email).await
        } else {
            railway_api::accounts::release_email(&pool, email).await
        };
        return result.map_err(|error| format!("{command} failed: {error:?}").into());
    }
    if let [command, email, account] = &args[..]
        && command == "grant-admin"
    {
        railway_api::accounts::grant_admin(&pool, email, account.parse()?)
            .await
            .map_err(|error| format!("admin grant failed: {error:?}"))?;
        return Ok(());
    }
    if let [command, run, class, from, to, seats @ ..] = &args[..]
        && command == "configure-tatkal"
    {
        let seats = seats
            .iter()
            .map(|seat| seat.parse())
            .collect::<Result<Vec<i32>, _>>()?;
        let opening = railway_api::quota::configure(
            &pool,
            run.parse()?,
            serde_json::from_value(serde_json::Value::String(class.clone()))?,
            from.parse()?,
            to.parse()?,
            &seats,
        )
        .await
        .map_err(|error| format!("Tatkal setup failed: {error:?}"))?;
        println!("{opening}");
        return Ok(());
    }
    if let [command, run, class] = &args[..]
        && command == "chart-tatkal"
    {
        railway_api::quota::chart(
            &pool,
            run.parse()?,
            serde_json::from_value(serde_json::Value::String(class.clone()))?,
        )
        .await
        .map_err(|error| format!("Tatkal chart release failed: {error:?}"))?;
        return Ok(());
    }
    if !args.is_empty() && !sandbox {
        return Err(
            "usage: railway-api [demo | migrate | issue-session OWNER_UUID | enable-sale RUN_UUID GRANTS_PER_SECOND CAPACITY [OPENS_AT_RFC3339] | configure-tatkal RUN CLASS FROM TO SEAT... | allow-tatkal OWNER_UUID | grant-admin EMAIL ACCOUNT_ID | revoke-admin EMAIL | release-email EMAIL | chart-tatkal RUN CLASS | publish-outbox | project-availability]"
                .into(),
        );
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
    let stripe = match std::env::var("PAYMENT_PROVIDER").as_deref() {
        Ok("simulated") | Err(std::env::VarError::NotPresent) => None,
        Ok("stripe") if sandbox => return Err("the demo uses simulated payments".into()),
        Ok("stripe") => {
            let settings = railway_api::stripe::Settings {
                secret_key: std::env::var("STRIPE_SECRET_KEY")?,
                publishable_key: std::env::var("STRIPE_PUBLISHABLE_KEY")?,
                webhook_secret: std::env::var("STRIPE_WEBHOOK_SECRET")?,
                allow_live: std::env::var("STRIPE_ALLOW_LIVE").as_deref() == Ok("true"),
                api_base: std::env::var("STRIPE_API_BASE").ok(),
            };
            let provider = railway_api::stripe::StripeProvider::new(pool.clone(), settings)?;
            Some(std::sync::Arc::new(provider))
        }
        _ => return Err("PAYMENT_PROVIDER must be simulated or stripe".into()),
    };
    let max_streams = std::env::var("QUEUE_MAX_STREAMS")
        .unwrap_or_else(|_| "128".into())
        .parse()?;
    let max_age = std::env::var("QUEUE_STREAM_MAX_AGE_SECONDS")
        .unwrap_or_else(|_| "30".into())
        .parse()?;
    let streams =
        railway_api::queue_stream::QueueStreams::new(max_streams, Duration::from_secs(max_age))?;
    let address_source = match std::env::var("CLIENT_ADDRESS_HEADER").as_deref() {
        Ok("x-real-ip") | Err(std::env::VarError::NotPresent) => AddressSource::RealIp,
        Ok("cloudfront-viewer-address") => AddressSource::CloudFront,
        _ => {
            return Err(
                "CLIENT_ADDRESS_HEADER must be x-real-ip or cloudfront-viewer-address".into(),
            );
        }
    };
    let trusted_proxy = match std::env::var("TRUSTED_PROXY_IP") {
        Ok(network) => Some(
            TrustedProxy::new(&network, address_source)
                .ok_or("TRUSTED_PROXY_IP must be an address or a network such as 10.0.0.0/16")?,
        ),
        Err(_) => None,
    };
    let events_published = match std::env::var("EVENT_PIPELINE").as_deref() {
        Ok("kafka") | Err(std::env::VarError::NotPresent) => true,
        Ok("off") => false,
        _ => return Err("EVENT_PIPELINE must be kafka or off".into()),
    };
    let queue_pool = database_pool(5).connect_with(database).await?;
    let hold_seconds = std::env::var("HOLD_SECONDS")
        .unwrap_or_else(|_| "300".into())
        .parse()?;
    let require_travellers = match std::env::var("REQUIRE_TRAVELLERS").as_deref() {
        Ok("true") | Err(std::env::VarError::NotPresent) => true,
        Ok("false") => false,
        _ => return Err("REQUIRE_TRAVELLERS must be true or false".into()),
    };
    let railway_waitlist = match std::env::var("WAITLIST_RULES").as_deref() {
        Ok("railway") | Err(std::env::VarError::NotPresent) => true,
        Ok("whole-groups") => false,
        _ => return Err("WAITLIST_RULES must be railway or whole-groups".into()),
    };
    let cancellation_charges = match std::env::var("CANCELLATION_RULES").as_deref() {
        Ok("railway") | Err(std::env::VarError::NotPresent) => true,
        Ok("full-refund") => false,
        _ => return Err("CANCELLATION_RULES must be railway or full-refund".into()),
    };
    let mailer = match std::env::var("SMTP_URL") {
        Ok(url) => Some(railway_api::mail::Mailer::new(
            pool.clone(),
            &url,
            &std::env::var("MAIL_FROM").map_err(|_| "SMTP_URL needs MAIL_FROM")?,
            &std::env::var("PUBLIC_URL").map_err(|_| "SMTP_URL needs PUBLIC_URL")?,
        )?),
        Err(_) => None,
    };
    let email = mailer.is_some();
    let service = Reservations::new(pool.clone(), hold_seconds)
        .map_err(|_| "HOLD_SECONDS must be between 1 and 600")?
        .require_travellers(require_travellers)
        .railway_waitlist(railway_waitlist)
        .require_confirmed_email(email)
        .cancellation_charges(cancellation_charges);
    let service = match &stripe {
        Some(stripe) => service.with_stripe(stripe.clone()),
        None => service,
    };
    let sweeper = service.clone();
    let expiry = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            // Expire first, so freed seats reach the waitlist in the same pass.
            match sweeper.expire_due().await {
                Ok(count) if count > 0 => tracing::info!(count, "holds expired"),
                Err(error) => tracing::error!(?error, "expiry pass failed"),
                _ => {}
            }
            if let Err(error) = sweeper.promote_waiters().await {
                tracing::error!(?error, "waitlist promotion failed");
            }
        }
    });
    let chart_hours: i32 = std::env::var("CHART_HOURS")
        .unwrap_or_else(|_| "8".into())
        .parse()?;
    if !(0..=24).contains(&chart_hours) {
        return Err("CHART_HOURS must be between 0 and 24".into());
    }
    let clerk = service.clone();
    let charts = tokio::spawn(async move {
        loop {
            if chart_hours > 0 {
                match clerk.prepare_charts(chart_hours).await {
                    Ok(count) if count > 0 => tracing::info!(count, "charts prepared"),
                    Err(error) => tracing::error!(?error, "charting failed"),
                    _ => {}
                }
            }
            // Lists from charts already prepared still have to close.
            if let Err(error) = clerk.close_waiting_lists().await {
                tracing::error!(?error, "closing waiting lists failed");
            }
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
    });
    let cleanup_pool = pool.clone();
    let cleanup = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(3600));
        loop {
            interval.tick().await;
            match railway_api::maintenance::purge(&cleanup_pool, events_published).await {
                Ok(0) => {}
                Ok(count) => tracing::info!(count, "expired records removed"),
                Err(error) => tracing::error!(%error, "cleanup failed"),
            }
        }
    });
    let payments = service.clone();
    let payment_provider = match &stripe {
        Some(stripe) => Provider::Stripe(stripe.clone()),
        None => Provider::Simulated(MockProvider::new(pool.clone(), decline)),
    };
    let worker = tokio::spawn(async move {
        loop {
            match payments.payment_tick(&payment_provider).await {
                Ok(count) if count == railway_api::payments::PAYMENT_BATCH_SIZE => continue,
                Ok(_) => {}
                Err(error) => tracing::error!(?error, "payment reconciliation failed"),
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    let post = tokio::spawn(async move {
        let Some(mailer) = mailer else { return };
        loop {
            match mailer.send_due().await {
                Ok(count) if count > 0 => continue,
                Ok(_) => {}
                Err(error) => tracing::error!(?error, "email pass failed"),
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
    let admission_pool = pool.clone();
    let admission_worker = tokio::spawn(async move {
        loop {
            if let Err(error) = railway_api::admission::admit(&admission_pool).await {
                tracing::error!(?error, "admission tick failed");
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    let address: SocketAddr = std::env::var("BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:8080".into())
        .parse()?;
    let listener = tokio::net::TcpListener::bind(address).await?;
    tracing::info!(%address, "local checkout API listening");
    let cache = std::env::var("REDIS_URL")
        .ok()
        .map(|url| AvailabilityCache::new(&url))
        .transpose()?;
    let listener_pool = queue_pool.clone();
    let worker_streams = streams.clone();
    let notifications = tokio::spawn(async move {
        worker_streams.listen(&listener_pool).await;
    });
    let metrics_pool = pool.clone();
    let backlog_sampler = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            let sample = railway_api::metrics::refresh_work_backlog(&metrics_pool);
            match tokio::time::timeout(Duration::from_secs(2), sample).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::warn!(%error, "backlog sample failed"),
                Err(_) => tracing::warn!("backlog sample timed out"),
            }
        }
    });
    let reads = availability::router(pool.clone(), cache)
        .merge(railway_api::search::router(pool.clone()))
        .layer(axum::middleware::from_fn_with_state(
            std::sync::Arc::new(railway_api::traffic::PeerLimits::new(trusted_proxy).concurrent(4)),
            railway_api::traffic::limit_peer,
        ));
    // A question occupies the model for seconds, so one visitor gets few of them.
    let assistant = std::env::var("AI_URL")
        .ok()
        .map(|address| railway_api::assistant::router(&address))
        .transpose()?
        .map(|router| {
            router.layer(axum::middleware::from_fn_with_state(
                std::sync::Arc::new(
                    railway_api::traffic::PeerLimits::new(trusted_proxy)
                        .budget(10, 60)
                        .concurrent(1),
                ),
                railway_api::traffic::limit_peer,
            ))
        });
    let has_assistant = assistant.is_some();
    let app = http::router(
        service,
        webhook_key,
        streams.clone(),
        queue_pool.clone(),
        trusted_proxy,
    )
    .merge(reads)
    .merge(assistant.unwrap_or_default());
    let app = railway_api::metrics::instrument(app.merge(railway_api::web::config(
        sandbox,
        hold_seconds,
        stripe.as_ref().map(|s| s.publishable_key()),
        email,
        has_assistant,
    )));
    let app = if sandbox {
        let app = app.merge(demo::router(pool.clone()).await?);
        eprintln!("Passenger demo ready at http://{address} (synthetic data, mock payments)");
        app
    } else {
        app
    };
    let site = std::env::var_os("WEB_DIR").or_else(|| sandbox.then(|| "web/dist".into()));
    // Test tickets must not turn up in search results, so being listed is a separate choice.
    let listed = std::env::var("SEARCH_ENGINES").as_deref() == Ok("allow");
    let address = std::env::var("PUBLIC_URL").ok();
    let address = address
        .as_deref()
        .map(railway_api::web::address)
        .transpose()?;
    let app = match site {
        Some(directory) => app.merge(railway_api::web::site(
            directory.as_ref(),
            stripe.is_some(),
            address.as_deref(),
            listed,
            pool.clone(),
        )?),
        None => app,
    };
    let result = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown().await;
        streams.stop();
    })
    .await;
    cleanup.abort();
    let _ = cleanup.await;
    backlog_sampler.abort();
    let _ = backlog_sampler.await;
    notifications.abort();
    let _ = notifications.await;
    charts.abort();
    let _ = charts.await;
    post.abort();
    let _ = post.await;
    admission_worker.abort();
    let _ = admission_worker.await;
    worker.abort();
    let _ = worker.await;
    expiry.abort();
    let _ = expiry.await;
    queue_pool.close().await;
    pool.close().await;
    result?;
    Ok(())
}

fn database_pool(max_connections: u32) -> PgPoolOptions {
    PgPoolOptions::new()
        .max_connections(max_connections)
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

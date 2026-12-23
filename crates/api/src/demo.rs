//! Explicit, loopback-only passenger sandbox. Neither this router nor the
//! synthetic identity issuer is mounted in the default API or deployment.
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    middleware,
    routing::post,
};
use railway_api::{quota, sessions, traffic};
use sqlx::{PgPool, postgres::PgConnectOptions};
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
};
use uuid::Uuid;

pub fn validate(
    address: SocketAddr,
    database: &PgConnectOptions,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if !address.ip().is_loopback() || !local(database.get_host()) {
        return Err("demo requires a loopback listener and local PostgreSQL".into());
    }
    Ok(())
}

fn local(host: &str) -> bool {
    host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

pub async fn router(pool: PgPool) -> Result<Router, sqlx::Error> {
    sqlx::raw_sql(include_str!("../web/fixtures.sql"))
        .execute(&pool)
        .await?;
    Ok(Router::new()
        .route(
            "/demo/session",
            post(guest).layer(middleware::from_fn_with_state(
                Arc::new(traffic::PeerLimits::new(None)),
                traffic::limit_peer,
            )),
        )
        .with_state(pool))
}

fn same_origin(headers: &HeaderMap) -> bool {
    let Some(host) = headers.get("host").and_then(|h| h.to_str().ok()) else {
        return false;
    };
    let Ok(authority) = host.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    local(authority.host().trim_matches(['[', ']']))
        && headers
            .get("origin")
            .is_some_and(|o| o == format!("http://{host}").as_str())
        && headers.get("x-rail-demo").is_some_and(|v| v == "1")
}

async fn guest(
    State(pool): State<PgPool>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, StatusCode> {
    if !same_origin(&headers) {
        return Err(StatusCode::FORBIDDEN);
    }
    let owner = Uuid::new_v4();
    let token = sessions::issue(&pool, owner)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    quota::allow(&pool, owner)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(serde_json::json!({"token":token})))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guest_issuer_is_local_and_explicit() {
        let address = "127.0.0.1:8080".parse().unwrap();
        assert!(validate(address, &"postgres://localhost/demo".parse().unwrap()).is_ok());
        assert!(validate(address, &"postgres://example.org/demo".parse().unwrap()).is_err());
        assert!(
            validate(
                "0.0.0.0:8080".parse().unwrap(),
                &"postgres://localhost/demo".parse().unwrap()
            )
            .is_err()
        );
        let mut headers = HeaderMap::new();
        headers.insert("host", "localhost:8080".parse().unwrap());
        headers.insert("origin", "http://localhost:8080".parse().unwrap());
        assert!(!same_origin(&headers));
        headers.insert("x-rail-demo", "1".parse().unwrap());
        assert!(same_origin(&headers));
        headers.insert("origin", "http://localhost:3000".parse().unwrap());
        assert!(!same_origin(&headers));
        headers.insert("host", "example.org".parse().unwrap());
        headers.insert("origin", "http://example.org".parse().unwrap());
        assert!(!same_origin(&headers));
    }
}

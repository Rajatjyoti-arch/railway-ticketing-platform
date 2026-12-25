//! Serves the built passenger site beside the API, so the browser stays on one origin.
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use std::path::Path;
use tower_http::services::{ServeDir, ServeFile};

pub fn config(demo: bool, hold_seconds: i32, stripe_key: Option<&str>, email: bool) -> Router {
    let body = serde_json::json!({
        "demo": demo, "payments": if stripe_key.is_some() { "stripe" } else { "simulated" },
        "stripe_key": stripe_key, "hold_seconds": hold_seconds, "email": email
    });
    Router::new().route("/v1/config", get(|| async { Json(body) }))
}

pub fn site(directory: &Path, stripe: bool) -> Result<Router, String> {
    let index = directory.join("index.html");
    if !index.is_file() {
        return Err(format!(
            "{} is missing; run `npm ci && npm run build` in web/",
            index.display()
        ));
    }
    // Page addresses are resolved in the browser, so they all load the same document.
    let page = ServeFile::new(index)
        .precompressed_br()
        .precompressed_gzip();
    let files = ServeDir::new(directory)
        .precompressed_br()
        .precompressed_gzip()
        .fallback(page);
    Ok(Router::new()
        .fallback_service(files)
        .layer(middleware::from_fn_with_state(stripe, browser_policy)))
}

const POLICY: &str = "default-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";
// The card form is Stripe's own page inside a frame, so card numbers never reach this site.
const STRIPE_POLICY: &str = "default-src 'self'; script-src 'self' https://js.stripe.com https://*.js.stripe.com; connect-src 'self' https://api.stripe.com; frame-src https://js.stripe.com https://*.js.stripe.com https://hooks.stripe.com; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";

async fn browser_policy(State(stripe): State<bool>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let api = ["/v1/", "/health/", "/demo/", "/metrics"]
        .iter()
        .any(|prefix| path.starts_with(prefix));
    let asset = path.starts_with("/assets/");
    let mut response = if api {
        StatusCode::NOT_FOUND.into_response()
    } else {
        next.run(request).await
    };
    // Asset names contain a content hash. A missing one must not become a cached page.
    let is_page = response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|kind| kind.as_bytes().starts_with(b"text/html"));
    if asset && is_page {
        response = StatusCode::NOT_FOUND.into_response();
    }
    let cache = if asset && response.status().is_success() {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    for (name, value) in [
        (
            header::CONTENT_SECURITY_POLICY,
            if stripe { STRIPE_POLICY } else { POLICY },
        ),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CACHE_CONTROL, cache),
        // The build stores compressed copies beside each file.
        (header::VARY, "accept-encoding"),
        // Remove only when the public launch checklist is complete.
        (header::HeaderName::from_static("x-robots-tag"), "noindex"),
    ] {
        response
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use tower::ServiceExt;

    #[tokio::test]
    async fn pages_fall_back_to_the_site_but_missing_apis_and_assets_do_not() {
        let dir = std::env::temp_dir().join(format!("rail-site-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        assert!(site(&dir, false).is_err());
        std::fs::write(dir.join("index.html"), "<title>site</title>").unwrap();
        std::fs::write(dir.join("assets/app-1.js"), "1").unwrap();
        let app = site(&dir, false).unwrap();
        for (path, status, cache) in [
            ("/", 200, "no-cache"),
            ("/trips/anything", 200, "no-cache"),
            (
                "/assets/app-1.js",
                200,
                "public, max-age=31536000, immutable",
            ),
            ("/assets/gone.js", 404, "no-cache"),
            ("/v1/unknown", 404, "no-cache"),
        ] {
            let request = Request::get(path).body(Body::empty()).unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status().as_u16(), status, "{path}");
            assert_eq!(response.headers()["cache-control"], cache, "{path}");
            assert!(response.headers().contains_key("content-security-policy"));
        }
        std::fs::write(dir.join("assets/app-1.js.br"), "small").unwrap();
        std::fs::write(dir.join("index.html.gz"), "page").unwrap();
        for (path, accepts, body) in [
            ("/assets/app-1.js", "gzip, br", "small"),
            ("/assets/app-1.js", "identity", "1"),
            ("/trips/anything", "gzip", "page"),
        ] {
            let request = Request::get(path)
                .header("accept-encoding", accepts)
                .body(Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.headers()["vary"], "accept-encoding");
            let bytes = axum::body::to_bytes(response.into_body(), 99).await;
            assert_eq!(bytes.unwrap(), body, "{path}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

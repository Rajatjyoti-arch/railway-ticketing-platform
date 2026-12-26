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

/// `public` is the site's own address once search engines may list it.
pub fn site(directory: &Path, stripe: bool, public: Option<&str>) -> Result<Router, String> {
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
    // Search engines may read every page. The noindex header, which they would not see on a page
    // they are told to skip, is what keeps a page out of their results.
    let mut robots = "User-agent: *\nAllow: /\nDisallow: /v1/\n".to_owned();
    let mut router = Router::new();
    if let Some(address) = public.map(|p| p.trim_end_matches('/')) {
        let map = directory.join("sitemap.xml");
        let map = std::fs::read_to_string(&map)
            .map_err(|error| format!("{} cannot be read: {error}", map.display()))?
            .replace("<loc>SITE", &format!("<loc>{address}"));
        robots.push_str(&format!("Sitemap: {address}/sitemap.xml\n"));
        router = router.route(
            "/sitemap.xml",
            get(|| async { ([(header::CONTENT_TYPE, "application/xml")], map) }),
        );
    } else {
        router = router.route("/sitemap.xml", get(|| async { StatusCode::NOT_FOUND }));
    }
    Ok(router
        .route("/robots.txt", get(|| async { robots }))
        .fallback_service(files)
        .layer(middleware::from_fn_with_state(
            (stripe, public.is_some()),
            browser_policy,
        )))
}

/// Pages anyone may find through a search engine. The rest belong to one passenger.
fn is_public(path: &str) -> bool {
    path == "/" || path == "/search" || route_page(path)
}

fn route_page(path: &str) -> bool {
    path.strip_prefix("/trains/")
        .and_then(|ends| ends.split_once('/'))
        .is_some_and(|(from, to)| {
            [from, to].iter().all(|end| {
                !end.is_empty() && end.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        })
}

/// The addresses `Page` in web/src/main.tsx knows. Any other gets the same document, which
/// says the page does not exist, with the status that says so to machines.
fn exists(path: &str) -> bool {
    is_public(path)
        || path
            .strip_prefix("/trip/")
            .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
        || matches!(
            path,
            "/index.html"
                | "/offline.html"
                | "/book"
                | "/recover"
                | "/trips"
                | "/sign-in"
                | "/forgot-password"
                | "/new-password"
                | "/confirm-email"
                | "/admin"
        )
}

const POLICY: &str = "default-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";
// The card form is Stripe's own page inside a frame, so card numbers never reach this site.
const STRIPE_POLICY: &str = "default-src 'self'; script-src 'self' https://js.stripe.com https://*.js.stripe.com; connect-src 'self' https://api.stripe.com; frame-src https://js.stripe.com https://*.js.stripe.com https://hooks.stripe.com; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";

async fn browser_policy(
    State((stripe, listed)): State<(bool, bool)>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    let (known, hidden) = (exists(path), !(listed && is_public(path)));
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
    } else if is_page && !known {
        *response.status_mut() = StatusCode::NOT_FOUND;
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
    ] {
        response
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    if is_page && hidden {
        response
            .headers_mut()
            .insert("x-robots-tag", HeaderValue::from_static("noindex"));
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
        assert!(site(&dir, false, None).is_err());
        std::fs::write(dir.join("index.html"), "<title>site</title>").unwrap();
        std::fs::write(dir.join("assets/app-1.js"), "1").unwrap();
        let app = site(&dir, false, None).unwrap();
        for (path, status, cache) in [
            ("/", 200, "no-cache"),
            ("/trips", 200, "no-cache"),
            ("/search", 200, "no-cache"),
            ("/trains/new-delhi-ndls/puri-puri", 200, "no-cache"),
            (
                "/trip/0190a1c2-0000-7000-8000-000000000000",
                200,
                "no-cache",
            ),
            ("/trip/anything", 404, "no-cache"),
            ("/trips/anything", 404, "no-cache"),
            ("/trains/ndls", 404, "no-cache"),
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

        // Only a site that asks to be found is listed, and never a passenger's own pages.
        assert!(site(&dir, false, Some("https://rail.example/")).is_err());
        std::fs::write(dir.join("sitemap.xml"), "<loc>SITE/search</loc>").unwrap();
        let listed = site(&dir, false, Some("https://rail.example/")).unwrap();
        let ask = async |app: &Router, path: &str| {
            let request = Request::get(path).body(Body::empty()).unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            let hidden = response.headers().contains_key("x-robots-tag");
            let body = axum::body::to_bytes(response.into_body(), 999).await;
            (hidden, String::from_utf8(body.unwrap().to_vec()).unwrap())
        };
        for (path, hidden) in [
            ("/", false),
            ("/search", false),
            ("/trips", true),
            ("/x", true),
        ] {
            assert_eq!(ask(&listed, path).await.0, hidden, "{path}");
            assert!(ask(&app, path).await.0, "{path}");
        }
        let map = ask(&listed, "/sitemap.xml").await.1;
        assert_eq!(map, "<loc>https://rail.example/search</loc>");
        let robots = ask(&listed, "/robots.txt").await.1;
        assert!(robots.ends_with("Sitemap: https://rail.example/sitemap.xml\n"));
        assert!(!ask(&app, "/robots.txt").await.1.contains("Sitemap"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

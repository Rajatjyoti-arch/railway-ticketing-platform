//! Serves the built passenger site beside the API, so the browser stays on one origin.
use axum::{
    Json, Router,
    extract::{Path as Ends, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use moka::future::Cache;
use sqlx::PgPool;
use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};
use tower_http::services::ServeDir;

pub fn config(
    demo: bool,
    hold_seconds: i32,
    stripe_key: Option<&str>,
    email: bool,
    assistant: bool,
) -> Router {
    let body = serde_json::json!({
        "demo": demo, "payments": if stripe_key.is_some() { "stripe" } else { "simulated" },
        "stripe_key": stripe_key, "hold_seconds": hold_seconds, "email": email,
        "assistant": assistant
    });
    Router::new().route("/v1/config", get(|| async { Json(body) }))
}

/// Checks `PUBLIC_URL` and returns it as `https://rail.example`, with nothing after the host.
pub fn address(value: &str) -> Result<String, &'static str> {
    let url = reqwest::Url::parse(value).map_err(|_| "PUBLIC_URL is not an address")?;
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
        return Err("PUBLIC_URL must use https");
    }
    let origin = url.origin().ascii_serialization();
    if url.as_str().trim_end_matches('/') != origin {
        return Err("PUBLIC_URL must be the site's address only, such as https://rail.example");
    }
    Ok(origin)
}

/// `address` is the site's own, from [`address()`]. `listed` lets search engines show its public pages.
pub fn site(
    directory: &Path,
    stripe: bool,
    address: Option<&str>,
    listed: bool,
    pool: PgPool,
) -> Result<Router, String> {
    let index = directory.join("index.html");
    let mut page = std::fs::read_to_string(&index).map_err(|error| {
        let index = index.display();
        format!("{index}: {error}; run `npm ci && npm run build` in web/")
    })?;
    let address = address.map(escape);
    // Programs that preview a link need the picture's full address.
    if let Some(address) = &address {
        page = page.replace("\"/share.jpg\"", &format!("\"{address}/share.jpg\""));
    }
    let page: Arc<str> = page.into();
    // Page addresses are resolved in the browser, so they all load the same document.
    let whole = Html(page.to_string());
    let files = ServeDir::new(directory)
        .append_index_html_on_directories(false)
        .precompressed_br()
        .precompressed_gzip()
        .fallback(get(|| async { whole }));
    // Search engines may read every page. The noindex header, which they would not see on a page
    // they are told to skip, is what keeps a page out of their results.
    let mut robots = "User-agent: *\nAllow: /\nDisallow: /v1/\n".to_owned();
    let mut router = Router::new();
    if listed {
        let address = address.as_ref().ok_or("SEARCH_ENGINES needs PUBLIC_URL")?;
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
        .route("/trains/{from}/{to}", get(route))
        .with_state(Routes {
            page,
            address,
            pool,
            names: Cache::builder()
                .time_to_live(Duration::from_secs(60))
                .build(),
        })
        .fallback_service(files)
        .layer(middleware::from_fn_with_state(
            (stripe, listed),
            browser_policy,
        )))
}

#[derive(Clone)]
struct Routes {
    page: Arc<str>,
    address: Option<String>,
    pool: PgPool,
    /// Every station's name by code. Any number of visitors cost one read a minute.
    names: Cache<(), Arc<HashMap<String, String>>>,
}

/// Search engines and link previews read a route's title and description without running the site.
async fn route(State(site): State<Routes>, Ends((from, to)): Ends<(String, String)>) -> Response {
    let read = site.names.try_get_with((), async {
        sqlx::query_as::<_, (String, String)>("SELECT code,name FROM stations LIMIT 10000")
            .fetch_all(&site.pool)
            .await
            .map(|rows| Arc::new(rows.into_iter().collect::<HashMap<_, _>>()))
    });
    // Without the database, the site itself explains what is wrong.
    let Ok(Ok(names)) = tokio::time::timeout(Duration::from_secs(1), read).await else {
        return Html(site.page.to_string()).into_response();
    };
    let ends = [&from, &to].map(|end| station(end).and_then(|code| names.get(&code)));
    match ends {
        [Some(a), Some(b)] if station(&from) != station(&to) => {
            let path = format!("/trains/{from}/{to}");
            Html(titled(&site.page, site.address.as_deref(), &path, a, b)).into_response()
        }
        _ => (StatusCode::NOT_FOUND, Html(site.page.to_string())).into_response(),
    }
}

/// Puts one route's words in the page. `Search` in web/src/search.tsx says the same.
fn titled(page: &str, address: Option<&str>, path: &str, from: &str, to: &str) -> String {
    let title = escape(&format!("{from} to {to} trains"));
    let about = escape(&format!(
        "Trains from {from} to {to}: times, classes, fares and running days. See live seats, hold them for your group and manage your trip. A test project: its tickets are not valid for travel."
    ));
    let mut page = page.to_owned();
    for (before, value) in [
        ("<title>", format!("{title} | Railpass")),
        ("name=\"description\" content=\"", about.clone()),
        ("property=\"og:title\" content=\"", title),
        ("property=\"og:description\" content=\"", about),
    ] {
        if let Some(start) = page.find(before).map(|at| at + before.len())
            && let Some(length) = page[start..].find(['"', '<'])
        {
            page.replace_range(start..start + length, &value);
        }
    }
    if let Some(address) = address {
        let link = format!("<link rel=\"canonical\" href=\"{address}{path}\" />\n  </head>");
        page = page.replacen("</head>", &link, 1);
    }
    page
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Pages anyone may find through a search engine. The rest belong to one passenger.
fn is_public(path: &str) -> bool {
    path == "/" || path == "/search" || route_page(path)
}

fn route_page(path: &str) -> bool {
    path.strip_prefix("/trains/")
        .and_then(|ends| ends.split_once('/'))
        .is_some_and(|(from, to)| station(from).is_some() && station(to).is_some())
}

/// The station code that ends `new-delhi-ndls`. Matches `ends` in web/src/search.tsx.
fn station(end: &str) -> Option<String> {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    let code = end.rsplit('-').next()?;
    (!code.is_empty() && !end.starts_with('-') && end.bytes().all(plain))
        .then(|| code.to_ascii_uppercase())
}

/// The addresses `Page` in web/src/main.tsx knows. Any other gets the same document, which
/// says the page does not exist, with the status that says so to machines.
fn exists(path: &str) -> bool {
    is_public(path)
        || path
            .strip_prefix("/trip/")
            .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok_and(|trip| trip.to_string() == id))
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
    let (known, public) = (exists(path), listed && is_public(path));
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
    if is_page && !(public && response.status().is_success()) {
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
        // Nothing listens here, as when the database is away.
        let away = PgPool::connect_lazy("postgres://127.0.0.1:1/none").unwrap();
        let site = |dir: &Path, address, listed| site(dir, false, address, listed, away.clone());
        assert!(site(&dir, None, false).is_err());
        let index = "<title>site</title><meta content=\"/share.jpg\" />";
        std::fs::write(dir.join("index.html"), index).unwrap();
        std::fs::write(dir.join("assets/app-1.js"), "1").unwrap();
        let app = site(&dir, None, false).unwrap();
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
            // The browser matches small letters only, so a success here would show "not found".
            (
                "/trip/0190A1C2-0000-7000-8000-000000000000",
                404,
                "no-cache",
            ),
            ("/trains/New-Delhi-NDLS/puri-puri", 404, "no-cache"),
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
        for (path, accepts, body) in [
            ("/assets/app-1.js", "gzip, br", "small"),
            ("/assets/app-1.js", "identity", "1"),
            ("/trips/anything", "gzip", index),
            ("/", "gzip", index),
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
        let own = Some("https://rail.example");
        assert!(site(&dir, own, true).is_err());
        std::fs::write(dir.join("sitemap.xml"), "<loc>SITE/search</loc>").unwrap();
        assert!(site(&dir, None, true).is_err());
        let listed = site(&dir, own, true).unwrap();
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
        let home = ask(&listed, "/").await.1;
        assert!(home.contains("\"https://rail.example/share.jpg\""));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_route_page_names_its_stations_without_a_browser() {
        let page = include_str!("../../../web/index.html");
        let path = "/trains/a-b-ab/howrah-hwh";
        let made = titled(
            page,
            Some("https://rail.example"),
            path,
            "A \"& <B>",
            "Howrah",
        );
        let name = "A &quot;&amp; &lt;B&gt; to Howrah trains";
        for part in [
            format!("<title>{name} | Railpass</title>"),
            format!("<meta property=\"og:title\" content=\"{name}\" />"),
            format!("<link rel=\"canonical\" href=\"https://rail.example{path}\" />"),
        ] {
            assert_eq!(made.matches(&part).count(), 1, "{part}");
        }
        let about = "content=\"Trains from A &quot;&amp; &lt;B&gt; to Howrah: times";
        assert_eq!(made.matches(about).count(), 2);
        assert!(!titled(page, None, path, "A", "B").contains("canonical"));
    }

    #[test]
    fn the_public_address_is_an_address_and_nothing_more() {
        for good in ["https://rail.example", "https://rail.example/"] {
            assert_eq!(address(good).unwrap(), "https://rail.example");
        }
        assert_eq!(
            address("http://127.0.0.1:8080").unwrap(),
            "http://127.0.0.1:8080"
        );
        for bad in [
            "",
            "rail.example",
            "http://rail.example",
            "ftp://localhost",
            "https://rail.example/app",
            "https://rail.example/?a=<b>",
            "https://me:secret@rail.example",
        ] {
            assert!(address(bad).is_err(), "{bad}");
        }
    }
}

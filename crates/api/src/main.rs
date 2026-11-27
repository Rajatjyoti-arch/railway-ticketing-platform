use axum::{Router, routing::get};
use std::net::SocketAddr;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let app = Router::new().route("/health/live", get(|| async { "ok" }));
    let address = SocketAddr::from(([127, 0, 0, 1], 8080));
    let listener = tokio::net::TcpListener::bind(address).await?;
    eprintln!("Listening on http://{address}");
    axum::serve(listener, app).await?;
    Ok(())
}

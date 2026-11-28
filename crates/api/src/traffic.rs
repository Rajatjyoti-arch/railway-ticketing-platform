use axum::{
    extract::{ConnectInfo, Request, State},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::Instant,
};

#[derive(Default)]
pub struct PeerLimits(Mutex<HashMap<IpAddr, (Instant, u32)>>);

pub async fn limit_peer(
    State(limits): State<Arc<PeerLimits>>,
    request: Request,
    next: Next,
) -> Response {
    // ConnectInfo comes from the socket. Forwarded headers are untrusted.
    if let Some(peer) = request.extensions().get::<ConnectInfo<SocketAddr>>() {
        let mut peers = limits.0.lock().expect("peer limiter lock");
        if peers.len() >= 8192 && !peers.contains_key(&peer.0.ip()) {
            peers.retain(|_, (start, _)| start.elapsed().as_secs() < 1);
            if peers.len() >= 8192 {
                return StatusCode::TOO_MANY_REQUESTS.into_response();
            }
        }
        let (start, count) = peers.entry(peer.0.ip()).or_insert((Instant::now(), 0));
        if start.elapsed().as_secs() >= 1 {
            *start = Instant::now();
            *count = 0;
        }
        if *count >= 120 {
            return (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "1")]).into_response();
        }
        *count += 1;
    }
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert("cache-control", "no-store".parse().unwrap());
    response
}

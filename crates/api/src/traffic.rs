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

pub struct PeerLimits {
    peers: Mutex<HashMap<IpAddr, (Instant, u32)>>,
    trusted_proxy: Option<IpAddr>,
}

impl PeerLimits {
    pub fn new(trusted_proxy: Option<IpAddr>) -> Self {
        Self {
            peers: Mutex::default(),
            trusted_proxy,
        }
    }

    fn client_ip(&self, peer: IpAddr, headers: &axum::http::HeaderMap) -> Option<IpAddr> {
        if Some(peer) != self.trusted_proxy {
            return Some(peer);
        }
        let mut forwarded = headers.get_all("x-real-ip").iter();
        let address = forwarded.next()?.to_str().ok()?.parse().ok()?;
        forwarded.next().is_none().then_some(address)
    }
}

pub async fn limit_peer(
    State(limits): State<Arc<PeerLimits>>,
    request: Request,
    next: Next,
) -> Response {
    // Only the configured socket peer may assert a client address.
    if let Some(peer) = request.extensions().get::<ConnectInfo<SocketAddr>>() {
        let Some(client) = limits.client_ip(peer.0.ip(), request.headers()) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let mut peers = limits.peers.lock().expect("peer limiter lock");
        if peers.len() >= 8192 && !peers.contains_key(&client) {
            peers.retain(|_, (start, _)| start.elapsed().as_secs() < 1);
            if peers.len() >= 8192 {
                return StatusCode::TOO_MANY_REQUESTS.into_response();
            }
        }
        let (start, count) = peers.entry(client).or_insert((Instant::now(), 0));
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderMap;

    #[test]
    fn accepts_only_one_address_from_the_configured_peer() {
        let proxy = "127.0.0.1".parse().unwrap();
        let direct = "127.0.0.2".parse().unwrap();
        let client = "192.0.2.5".parse().unwrap();
        let limits = PeerLimits::new(Some(proxy));
        let mut headers = HeaderMap::new();
        assert_eq!(limits.client_ip(proxy, &headers), None);
        headers.append("x-real-ip", "192.0.2.5".parse().unwrap());
        assert_eq!(limits.client_ip(proxy, &headers), Some(client));
        assert_eq!(limits.client_ip(direct, &headers), Some(direct));
        assert_eq!(
            PeerLimits::new(None).client_ip(proxy, &headers),
            Some(proxy)
        );
        headers.append("x-real-ip", "192.0.2.6".parse().unwrap());
        assert_eq!(limits.client_ip(proxy, &headers), None);
    }
}

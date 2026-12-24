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

/// Where a trusted proxy writes the visitor's address.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AddressSource {
    /// `X-Real-IP: address`
    RealIp,
    /// `CloudFront-Viewer-Address: address:port`, with no brackets around IPv6.
    CloudFront,
}

impl AddressSource {
    fn header(self) -> &'static str {
        match self {
            Self::RealIp => "x-real-ip",
            Self::CloudFront => "cloudfront-viewer-address",
        }
    }

    fn read(self, value: &str) -> Option<IpAddr> {
        let address = match self {
            Self::RealIp => value,
            Self::CloudFront => value.rsplit_once(':')?.0,
        };
        address.parse().ok()
    }
}

/// Only connections from this network may state a visitor's address.
#[derive(Clone, Copy, Debug)]
pub struct TrustedProxy {
    network: IpAddr,
    prefix: u8,
    source: AddressSource,
}

impl TrustedProxy {
    /// Accepts one address, or a network such as `10.0.0.0/16`.
    pub fn new(network: &str, source: AddressSource) -> Option<Self> {
        let (address, prefix) = match network.split_once('/') {
            Some((address, prefix)) => (address, Some(prefix.parse().ok()?)),
            None => (network, None),
        };
        let network: IpAddr = address.parse().ok()?;
        let longest = if network.is_ipv4() { 32 } else { 128 };
        let prefix = prefix.unwrap_or(longest);
        // Trusting every address would let any visitor choose their own.
        (1..=longest).contains(&prefix).then_some(Self {
            network,
            prefix,
            source,
        })
    }

    fn contains(self, peer: IpAddr) -> bool {
        match (self.network, peer) {
            (IpAddr::V4(a), IpAddr::V4(b)) => {
                (u32::from(a) ^ u32::from(b)) >> (32 - self.prefix) == 0
            }
            (IpAddr::V6(a), IpAddr::V6(b)) => {
                (u128::from(a) ^ u128::from(b)) >> (128 - self.prefix) == 0
            }
            _ => false,
        }
    }
}

pub struct PeerLimits {
    peers: Mutex<HashMap<IpAddr, Usage>>,
    trusted_proxy: Option<TrustedProxy>,
    requests: u32,
    window_seconds: u64,
    concurrent: u32,
}

struct Usage {
    window: Instant,
    requests: u32,
    active: u32,
}

/// The visitor's network, for limits that combine it with something else.
#[derive(Clone, Copy)]
pub struct ClientNetwork(pub IpAddr);

const TRACKED_CLIENTS: usize = 8192;

impl PeerLimits {
    pub fn new(trusted_proxy: Option<TrustedProxy>) -> Self {
        Self {
            peers: Mutex::default(),
            trusted_proxy,
            requests: 120,
            window_seconds: 1,
            concurrent: u32::MAX,
        }
    }

    /// Allow `requests` per client in each fixed window of `window_seconds`.
    pub fn budget(mut self, requests: u32, window_seconds: u64) -> Self {
        self.requests = requests;
        self.window_seconds = window_seconds;
        self
    }

    /// Allow one client this many unfinished requests at a time. Without it, slow
    /// requests from one client could occupy every shared slot.
    pub fn concurrent(mut self, concurrent: u32) -> Self {
        self.concurrent = concurrent;
        self
    }

    fn enter(&self, client: IpAddr) -> bool {
        let mut peers = self.peers.lock().expect("peer limiter lock");
        if peers.len() >= TRACKED_CLIENTS && !peers.contains_key(&client) {
            let window = self.window_seconds;
            peers.retain(|_, u| u.active > 0 || u.window.elapsed().as_secs() < window);
            // Forget the quietest client instead of refusing everyone new.
            if peers.len() >= TRACKED_CLIENTS {
                let idle = peers.iter().filter(|(_, u)| u.active == 0);
                let Some(quietest) = idle.min_by_key(|(_, u)| u.requests).map(|(ip, _)| *ip) else {
                    return false;
                };
                peers.remove(&quietest);
            }
        }
        let usage = peers.entry(client).or_insert(Usage {
            window: Instant::now(),
            requests: 0,
            active: 0,
        });
        if usage.window.elapsed().as_secs() >= self.window_seconds {
            usage.window = Instant::now();
            usage.requests = 0;
        }
        if usage.requests >= self.requests || usage.active >= self.concurrent {
            return false;
        }
        usage.requests += 1;
        usage.active += 1;
        true
    }

    fn client_ip(&self, peer: IpAddr, headers: &axum::http::HeaderMap) -> Option<IpAddr> {
        let peer = peer.to_canonical();
        let Some(proxy) = self.trusted_proxy.filter(|proxy| proxy.contains(peer)) else {
            return Some(peer);
        };
        let mut forwarded = headers.get_all(proxy.source.header()).iter();
        let address = proxy.source.read(forwarded.next()?.to_str().ok()?)?;
        forwarded.next().is_none().then_some(address)
    }
}

// One IPv6 subscriber usually controls a whole /64, so count it as one client.
fn network(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) & !u128::from(u64::MAX)).into()),
        v4 => v4,
    }
}

// Released when the request ends or its client disconnects.
struct Active(Arc<PeerLimits>, IpAddr);

impl Drop for Active {
    fn drop(&mut self) {
        let mut peers = self.0.peers.lock().expect("peer limiter lock");
        if let Some(usage) = peers.get_mut(&self.1) {
            usage.active = usage.active.saturating_sub(1);
        }
    }
}

pub async fn limit_peer(
    State(limits): State<Arc<PeerLimits>>,
    mut request: Request,
    next: Next,
) -> Response {
    let mut active = None;
    // Only the configured socket peer may assert a client address.
    if let Some(peer) = request.extensions().get::<ConnectInfo<SocketAddr>>() {
        let Some(client) = limits.client_ip(peer.0.ip(), request.headers()) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let client = network(client);
        if !limits.enter(client) {
            let wait = limits.window_seconds.to_string();
            return (StatusCode::TOO_MANY_REQUESTS, [("retry-after", wait)]).into_response();
        }
        request.extensions_mut().insert(ClientNetwork(client));
        active = Some(Active(limits.clone(), client));
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    // Only the public station list asks to be kept. Everything else must not be.
    if !headers
        .get("cache-control")
        .is_some_and(|value| value.as_bytes().starts_with(b"public"))
    {
        headers.insert("cache-control", "no-store".parse().unwrap());
    }
    drop(active);
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderMap;

    #[test]
    fn an_ipv6_subscriber_is_one_client() {
        let ip = |s: &str| network(s.parse().unwrap());
        assert_eq!(ip("2001:db8::1"), ip("2001:db8::ffff:2"));
        assert_ne!(ip("2001:db8::1"), ip("2001:db8:0:1::1"));
        assert_eq!(ip("::ffff:192.0.2.1"), ip("192.0.2.1"));
    }

    #[test]
    fn accepts_only_one_address_from_the_configured_peer() {
        let proxy = "127.0.0.1".parse().unwrap();
        let direct = "127.0.0.2".parse().unwrap();
        let client = "192.0.2.5".parse().unwrap();
        let limits = PeerLimits::new(TrustedProxy::new("127.0.0.1", AddressSource::RealIp));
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
    #[test]
    fn visitors_behind_cloudfront_are_told_apart_and_cannot_choose_an_address() {
        let proxy = TrustedProxy::new("10.0.0.0/16", AddressSource::CloudFront);
        let limits = PeerLimits::new(proxy);
        let read = |peer: &str, value: &str| {
            let mut headers = HeaderMap::new();
            headers.append("cloudfront-viewer-address", value.parse().unwrap());
            limits.client_ip(peer.parse().unwrap(), &headers)
        };
        let ip = |value: &str| Some(value.parse::<IpAddr>().unwrap());
        assert_eq!(read("10.0.9.9", "192.0.2.5:443"), ip("192.0.2.5"));
        assert_eq!(read("::ffff:10.0.9.9", "192.0.2.5:443"), ip("192.0.2.5"));
        assert_eq!(read("10.0.9.9", "2001:db8::1:443"), ip("2001:db8::1"));
        assert_eq!(read("10.0.9.9", "192.0.2.5"), None);
        assert_eq!(read("10.1.0.1", "192.0.2.5:443"), ip("10.1.0.1"));
        for bad in ["", "10.0.0.0/0", "10.0.0.0/33", "10.0.0.0/x", "host"] {
            assert!(
                TrustedProxy::new(bad, AddressSource::RealIp).is_none(),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_full_table_still_admits_new_clients_and_keeps_busy_ones() {
        let limits = PeerLimits::new(None).budget(2, 60).concurrent(1);
        let ip = |n: u32| IpAddr::V4((0x0a00_0000 + n).into());
        assert!(limits.enter(ip(0)));
        assert!(!limits.enter(ip(0)), "one unfinished request at a time");
        for n in 1..TRACKED_CLIENTS as u32 {
            assert!(limits.enter(ip(n)));
            limits.peers.lock().unwrap().get_mut(&ip(n)).unwrap().active = 0;
        }
        assert!(limits.enter(ip(1_000_000)));
        let peers = limits.peers.lock().unwrap();
        assert_eq!(peers.len(), TRACKED_CLIENTS);
        assert!(peers.contains_key(&ip(0)));
    }
}

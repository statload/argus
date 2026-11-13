//! In-process token buckets and queue backpressure. Single-server deployment: no Redis.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Instant;

/// The client address that per-address limits are keyed by. Behind a trusted reverse proxy
/// (`trust_forwarded_for`) it is the last `X-Forwarded-For` entry, the address the proxy saw;
/// otherwise the TCP peer. IPv6 addresses count per /64, the block one subscriber usually gets.
pub fn client_key(trust_forwarded_for: bool, headers: &axum::http::HeaderMap, peer: Option<std::net::SocketAddr>) -> String {
    use std::net::IpAddr;
    let forwarded = trust_forwarded_for
        .then(|| headers.get_all("x-forwarded-for").iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(',')).last())
        .flatten()
        .and_then(|last| last.trim().parse::<IpAddr>().ok());
    match forwarded.or(peer.map(|p| p.ip())) {
        Some(IpAddr::V6(v6)) if v6.to_ipv4_mapped().is_none() => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
        Some(IpAddr::V6(v6)) => v6.to_ipv4_mapped().map(|v4| v4.to_string()).unwrap_or_default(),
        Some(ip) => ip.to_string(),
        None => "unknown".into(),
    }
}

pub struct Limiter {
    rate: f64,
    burst: f64,
    buckets: Mutex<HashMap<String, (f64, Instant)>>,
}

impl Limiter {
    pub fn new(rate: f64, burst: f64) -> Self {
        Limiter { rate, burst, buckets: Mutex::new(HashMap::new()) }
    }

    /// Takes `cost` tokens for `key`. On refusal returns the seconds until enough tokens exist.
    pub fn take(&self, key: &str, cost: f64) -> Result<(), u64> {
        let now = Instant::now();
        let mut buckets = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        if buckets.len() > 50_000 {
            // Bounded memory under key churn (e.g. many client addresses): drop full buckets.
            let (rate, burst) = (self.rate, self.burst);
            buckets.retain(|_, (tokens, at)| *tokens + now.duration_since(*at).as_secs_f64() * rate < burst);
        }
        let (tokens, at) = buckets.entry(key.to_string()).or_insert((self.burst, now));
        *tokens = (*tokens + now.duration_since(*at).as_secs_f64() * self.rate).min(self.burst);
        *at = now;
        // A request larger than the burst can never fit: charge what the bucket can hold so a
        // legal maximum-size batch is not starved forever.
        let cost = cost.min(self.burst);
        if *tokens >= cost {
            *tokens -= cost;
            Ok(())
        } else {
            Err((((cost - *tokens) / self.rate).ceil() as u64).clamp(1, 3600))
        }
    }
}

/// Cached view of the job queue depth, refreshed by a background task. Ingest reads an atomic;
/// it never queries the queue on the request path.
#[derive(Default)]
pub struct Backpressure {
    queued: AtomicI64,
    engaged: AtomicBool,
}

impl Backpressure {
    pub fn update(&self, queued: i64, max: i64) {
        self.queued.store(queued, Ordering::Relaxed);
        // Hysteresis: release only once the backlog has drained to 80 %.
        let engaged = self.engaged.load(Ordering::Relaxed);
        if !engaged && queued > max {
            self.engaged.store(true, Ordering::Relaxed);
        } else if engaged && queued < max * 4 / 5 {
            self.engaged.store(false, Ordering::Relaxed);
        }
    }
    pub fn engaged(&self) -> bool {
        self.engaged.load(Ordering::Relaxed)
    }
    pub fn queued(&self) -> i64 {
        self.queued.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_key_trusts_forwarded_for_only_when_told() {
        let mut h = axum::http::HeaderMap::new();
        h.append("x-forwarded-for", "198.51.100.7, 203.0.113.9".parse().unwrap());
        let peer = Some("10.0.0.2:5000".parse().unwrap());
        assert_eq!(client_key(false, &h, peer), "10.0.0.2");
        assert_eq!(client_key(true, &h, peer), "203.0.113.9", "the entry the proxy appended");
        h.insert("x-forwarded-for", "2001:db8:1:2:3:4:5:6".parse().unwrap());
        assert_eq!(client_key(true, &h, peer), "2001:db8:1:2::/64");
        h.insert("x-forwarded-for", "not an address".parse().unwrap());
        assert_eq!(client_key(true, &h, peer), "10.0.0.2");
    }

    #[test]
    fn bucket_refuses_then_reports_wait() {
        let l = Limiter::new(10.0, 20.0);
        assert!(l.take("p", 20.0).is_ok());
        let wait = l.take("p", 10.0).unwrap_err();
        assert_eq!(wait, 1);
        assert!(l.take("other", 5.0).is_ok());
        // Oversized cost is clamped to the burst instead of being unsatisfiable.
        let l = Limiter::new(10.0, 20.0);
        assert!(l.take("p", 500.0).is_ok());
    }

    #[test]
    fn backpressure_hysteresis() {
        let b = Backpressure::default();
        b.update(1001, 1000);
        assert!(b.engaged());
        b.update(900, 1000);
        assert!(b.engaged());
        b.update(799, 1000);
        assert!(!b.engaged());
    }
}

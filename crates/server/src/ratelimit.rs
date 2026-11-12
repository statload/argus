//! In-process token buckets and queue backpressure. Single-server deployment: no Redis.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Instant;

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

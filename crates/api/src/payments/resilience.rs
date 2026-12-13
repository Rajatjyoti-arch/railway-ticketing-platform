use crate::metrics::PAYMENT_CIRCUIT;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const FAILURE_LIMIT: u8 = 5;
const COOLDOWN: Duration = Duration::from_secs(10);
pub(super) const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Default)]
pub(crate) struct ProviderBreaker(Arc<Mutex<Circuit>>);

#[derive(Default)]
struct Circuit {
    failures: u8,
    next_probe: Option<Instant>,
    generation: u64,
}

// A permit carries the circuit generation so late completions cannot affect a
// newer recovery attempt. The mutex is never held across provider or DB calls.
pub(super) struct Permit(u64);

impl ProviderBreaker {
    pub(super) fn enter(&self, now: Instant) -> Option<Permit> {
        let mut circuit = self.0.lock().unwrap();
        if let Some(deadline) = circuit.next_probe {
            if now < deadline {
                return None;
            }
            // Admit exactly one half-open probe. Its reservation expires even
            // when the task is cancelled before reporting the result.
            circuit.next_probe = Some(now + COOLDOWN);
            circuit.generation += 1;
            PAYMENT_CIRCUIT.with_label_values(&["half_open"]).inc();
        }
        Some(Permit(circuit.generation))
    }

    pub(super) fn finish(&self, permit: Permit, available: bool, now: Instant) {
        let mut circuit = self.0.lock().unwrap();
        if permit.0 != circuit.generation {
            return;
        }
        if available {
            circuit.failures = 0;
            if circuit.next_probe.take().is_some() {
                PAYMENT_CIRCUIT.with_label_values(&["closed"]).inc();
                tracing::info!("payment provider circuit closed");
            }
        } else {
            circuit.failures += 1;
            if circuit.failures >= FAILURE_LIMIT || circuit.next_probe.is_some() {
                circuit.failures = 0;
                circuit.next_probe = Some(now + COOLDOWN);
                circuit.generation += 1;
                PAYMENT_CIRCUIT.with_label_values(&["open"]).inc();
                tracing::warn!("payment provider circuit opened");
            }
        }
    }
}

/// Equal jitter keeps retries apart and also guarantees a nonzero minimum.
pub(super) fn retry_ms(state: &str, retries: i16, entropy: u32) -> i32 {
    let ceiling = match state {
        "PENDING" => 16_000,
        "REVIEW_REQUIRED" => return 45_000 + (entropy % 15_001) as i32,
        _ => 60_000,
    };
    let window = (2_000_u32 << retries.clamp(0, 5)).min(ceiling);
    (window / 2 + entropy % (window / 2 + 1)) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_probe_can_recover_and_stale_completions_are_ignored() {
        let breaker = ProviderBreaker::default();
        let replica = breaker.clone();
        let now = Instant::now();
        let late = breaker.enter(now).unwrap();
        for _ in 0..FAILURE_LIMIT {
            breaker.finish(breaker.enter(now).unwrap(), false, now);
        }
        breaker.finish(late, true, now);
        assert!(
            replica
                .enter(now + COOLDOWN - Duration::from_millis(1))
                .is_none()
        );
        let probe = replica.enter(now + COOLDOWN).unwrap();
        assert!(breaker.enter(now + COOLDOWN).is_none());
        replica.finish(probe, false, now + COOLDOWN);
        assert!(breaker.enter(now + COOLDOWN).is_none());
        let abandoned = breaker.enter(now + COOLDOWN * 2).unwrap();
        let next = now + COOLDOWN * 3;
        let recovered = breaker.enter(next).unwrap();
        breaker.finish(abandoned, true, next);
        assert!(replica.enter(next).is_none());
        breaker.finish(recovered, true, next);
        assert!(replica.enter(next).is_some());
        assert!(breaker.enter(next).is_some());
    }

    #[test]
    fn healthy_attempt_resets_consecutive_failures() {
        let breaker = ProviderBreaker::default();
        let now = Instant::now();
        for _ in 0..2 {
            for _ in 1..FAILURE_LIMIT {
                breaker.finish(breaker.enter(now).unwrap(), false, now);
            }
            breaker.finish(breaker.enter(now).unwrap(), true, now);
        }
    }

    #[test]
    fn jitter_grows_then_saturates_and_keeps_review_traffic_low() {
        for (i, floor) in [1000, 2000, 4000, 8000, 16000, 30000]
            .into_iter()
            .enumerate()
        {
            assert_eq!(retry_ms("REFUND_PENDING", i as i16, 0), floor);
            assert_eq!(
                retry_ms("REFUND_PENDING", i as i16, floor as u32),
                floor * 2
            );
        }
        assert_eq!(retry_ms("PENDING", i16::MAX, 8_000), 16_000);
        assert_eq!(retry_ms("REVIEW_REQUIRED", 0, 0), 45_000);
        assert_eq!(retry_ms("REVIEW_REQUIRED", 5, 15_000), 60_000);
    }
}

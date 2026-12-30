//! CPU time budget for one scanner process, independent of OS timer granularity.
//! Positive balance is CPU time owed. An idle process can save at most 100 ms.
use std::time::Duration;

#[derive(Debug)]
pub struct Budget {
    balance_us: i128,
}

const BURST: i128 = 100_000;
const SHARE: i128 = 70;

impl Default for Budget {
    fn default() -> Self {
        Self { balance_us: -BURST }
    }
}

impl Budget {
    /// Pass actual elapsed wall and process CPU times, including any previous
    /// wait. Never assume that the requested delay elapsed. Bound the debt to
    /// 50 ms of CPU. The worker splits long waits for cancellation checks.
    pub fn charge(&mut self, wall: Duration, cpu: Duration) -> Duration {
        let earned = wall.as_micros() as i128 * SHARE / 100;
        self.balance_us =
            (self.balance_us + cpu.as_micros() as i128 - earned).clamp(-BURST, 50_000);
        if self.balance_us <= 0 {
            return Duration::ZERO;
        }
        let ms = (self.balance_us as u64 * 100).div_ceil(SHARE as u64 * 1000);
        Duration::from_millis(ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_scans_and_io_waits_do_not_trigger_throttling() {
        let mut budget = Budget::default();
        for _ in 0..15 {
            assert!(
                budget
                    .charge(Duration::from_millis(20), Duration::from_millis(20))
                    .is_zero()
            );
        }
        for _ in 0..3000 {
            assert!(
                budget
                    .charge(Duration::from_millis(20), Duration::from_millis(5))
                    .is_zero()
            );
        }
    }

    #[test]
    fn actual_time_pays_debt_and_idle_credit_is_bounded() {
        let mut budget = Budget::default();
        budget.charge(Duration::MAX, Duration::ZERO);
        assert_eq!(
            budget.charge(Duration::from_secs(1), Duration::from_secs(1)),
            Duration::from_millis(72)
        );
        assert_eq!(
            budget.charge(Duration::ZERO, Duration::ZERO),
            Duration::from_millis(72)
        );
        assert!(
            budget
                .charge(Duration::from_millis(100), Duration::ZERO)
                .is_zero()
        );
    }

    #[test]
    fn continuous_work_stays_in_budget_with_coarse_cpu_accounting() {
        for (work, tick) in [
            (20_000, 1u64),
            (20_000, 15_625),
            (100_000, 1),
            (100_000, 15_625),
        ] {
            let mut budget = Budget::default();
            let (mut wall, mut used, mut prior) = (0u64, 0u64, 0u64);
            let mut wait = 0;
            while wall < 60_000_000 {
                wall += work + wait;
                used += work;
                let measured = used / tick * tick;
                let pause = budget.charge(
                    Duration::from_micros(work + wait),
                    Duration::from_micros(measured - prior),
                );
                prior = measured;
                wait = pause.as_micros() as u64;
                assert!(wait <= 72_000);
            }
            assert!((41_000_000..=43_000_000).contains(&used), "{used}");
        }
    }
}

//! One monitor and one UI loop. The monitor samples an awake-time clock.
//! A single outstanding sequence is also the atomic decision point for
//! acknowledgement, orderly disarm and timeout. No locks or timer callbacks.
use std::{
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};

const LIMIT: Duration = Duration::from_secs(3);
const MAX_GAP: Duration = Duration::from_millis(500);
const FREE: u32 = 0;
const STALLED: u32 = u32::MAX - 1;
const OFF: u32 = u32::MAX;

#[derive(Default)]
pub struct Signal(AtomicU32);

impl Signal {
    pub const fn new() -> Self {
        Self(AtomicU32::new(FREE))
    }

    /// Called only when the UI loop has dequeued this specific probe.
    pub fn acknowledge(&self, sequence: u32) -> bool {
        (1..STALLED).contains(&sequence) && self.claim(sequence, FREE)
    }

    /// Disarm on normal exit or a failed post. Never turn either into a hang.
    pub fn stop(&self) {
        self.0.store(OFF, Ordering::Release);
    }

    fn claim(&self, expected: u32, next: u32) -> bool {
        self.0
            .compare_exchange(expected, next, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Post(u32),
    Wait,
    Stopped,
    Unresponsive(Duration),
}

pub struct Monitor<'a> {
    signal: &'a Signal,
    sequence: u32,
    since: Duration,
    last: Duration,
}

impl<'a> Monitor<'a> {
    pub fn new(signal: &'a Signal) -> Self {
        Self {
            signal,
            sequence: 0,
            since: Duration::ZERO,
            last: Duration::ZERO,
        }
    }

    /// Poll from the owner of the timer only. A long observation gap
    /// provides no evidence about the UI, so restart the observation
    /// interval without posting another copy of the pending message.
    pub fn sample(&mut self, now: Duration) -> Step {
        let gap = now.checked_sub(self.last);
        self.last = now;
        let pending = self.signal.0.load(Ordering::Acquire);
        match pending {
            OFF | STALLED => Step::Stopped,
            FREE => {
                let next = self.sequence + 1;
                if next >= STALLED || !self.signal.claim(FREE, next) {
                    self.signal.stop();
                    return Step::Stopped;
                }
                self.sequence = next;
                self.since = now;
                Step::Post(next)
            }
            _ if pending != self.sequence => Step::Stopped,
            _ if gap.is_none_or(|d| d > MAX_GAP) => {
                self.since = now;
                Step::Wait
            }
            _ => {
                let age = now.saturating_sub(self.since);
                if age > LIMIT && self.signal.claim(pending, STALLED) {
                    Step::Unresponsive(age)
                } else {
                    Step::Wait
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sequence_exhaustion_never_reuses_an_acknowledgement() {
        let signal = Signal::default();
        let mut monitor = Monitor::new(&signal);
        monitor.sequence = STALLED - 2;
        assert_eq!(monitor.sample(Duration::ZERO), Step::Post(STALLED - 1));
        assert!(signal.acknowledge(STALLED - 1));
        assert_eq!(monitor.sample(Duration::ZERO), Step::Stopped);
        assert!(!signal.acknowledge(STALLED));
    }
}

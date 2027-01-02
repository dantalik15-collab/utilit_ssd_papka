//! A single report request. Each refresh has a private, bounded channel.
//! Draining the queue before paint coalesces updates and skips revoked rows.
use crate::{
    Size,
    binding::Check,
    scan::{Reading, Schedule},
    snapshot::{Outcome, Snapshot},
};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

pub const ATTEMPTS: usize = 3;
pub const TIMEOUT: Duration = Duration::from_secs(15);
pub type Change = Option<(usize, Reading)>;
pub type Scan =
    fn(Schedule, &mut dyn FnMut(Change), &AtomicBool, &mut dyn FnMut(u32)) -> Check<Outcome>;

const FIRST_UPDATE: Duration = Duration::from_millis(500);
const INTERVAL: Duration = Duration::from_millis(250);
const COUNT_EVENTS: usize = (TIMEOUT.as_millis() / INTERVAL.as_millis()) as usize;
// Include every possible count without displacing a row, reset or final result.
const CAPACITY: usize = ATTEMPTS * 4 + COUNT_EVENTS;

#[derive(Default)]
struct Pace(Duration);
impl Pace {
    fn due(&mut self, elapsed: Duration) -> bool {
        if elapsed >= TIMEOUT || elapsed.saturating_sub(self.0) < INTERVAL {
            return false;
        }
        self.0 = elapsed;
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preview {
    pub slow_start: bool,
    pub visited: u32,
    pub rows: [Size; 3],
    pub attempt: usize,
}
impl Default for Preview {
    fn default() -> Self {
        Self {
            slow_start: false,
            rows: [Size::Pending; 3],
            visited: 0,
            attempt: 1,
        }
    }
}
impl Preview {
    fn apply(&mut self, change: Change) -> Check<()> {
        if let Some((i, reading)) = change {
            let row = self.rows.get_mut(i).ok_or("invalid progress slot")?;
            if *row != Size::Pending || reading.size == Size::Pending {
                return Err("duplicate or empty progress");
            }
            *row = reading.size;
        } else {
            if self.attempt >= ATTEMPTS {
                return Err("retry budget exceeded");
            }
            self.attempt += 1;
            self.visited = 0;
            self.rows.fill(Size::Pending);
        }
        Ok(())
    }
    fn matches(self, snapshot: &Snapshot) -> bool {
        let nodes = snapshot.folders();
        self.rows
            .iter()
            .enumerate()
            .all(|(i, row)| *row == Size::Complete(nodes[i + 1].total()))
    }
}

enum Event {
    Visited(u32),
    Change(Change),
    Done(Check<Outcome>),
}
pub enum Update {
    Idle,
    Waiting(Preview),
    Ready(Snapshot),
    Summary([Reading; 3]),
    Stopped(&'static str),
}
pub struct Job {
    cancelled: Arc<AtomicBool>,
    incoming: Receiver<Event>,
    started: Instant,
    preview: Preview,
}
impl Drop for Job {
    fn drop(&mut self) {
        // Do not join a worker that may be inside a synchronous OS call.
        self.cancelled.store(true, Ordering::Release);
    }
}
impl Job {
    pub fn start(scan: Scan, schedule: Schedule, wake: impl Fn() + Send + 'static) -> Check<Self> {
        let (send, incoming) = mpsc::sync_channel(CAPACITY);
        let started = Instant::now();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancelled);
        std::thread::Builder::new()
            .spawn(move || {
                let notify = |message| {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    // Losing even one reset or result invalidates the batch.
                    // Signal independently of queue capacity and wake the UI.
                    if send.try_send(message).is_err() {
                        stop.store(true, Ordering::Release);
                    }
                    wake();
                };
                let mut pace = Pace::default();
                let result = scan(
                    schedule,
                    &mut |change| notify(Event::Change(change)),
                    &stop,
                    &mut |count| {
                        if pace.due(started.elapsed()) {
                            notify(Event::Visited(count));
                        }
                    },
                );
                notify(Event::Done(result));
            })
            .map_err(|_| "report worker")?;
        Ok(Self {
            cancelled,
            incoming,
            started,
            preview: Preview::default(),
        })
    }
    pub fn remaining(&self) -> Duration {
        TIMEOUT.saturating_sub(self.started.elapsed())
    }
    /// One wake-up for an unusually slow first update. Any progress,
    /// including a reset, permanently disarms it for this request.
    pub fn next_wait(&self) -> Duration {
        if self.preview == Preview::default() {
            FIRST_UPDATE.saturating_sub(self.started.elapsed())
        } else {
            self.remaining()
        }
    }
    /// Terminal results and errors close this job even if a caller retains it.
    pub fn poll(&mut self) -> Check<Update> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err("report closed");
        }
        let result = self.drain();
        if self.cancelled.load(Ordering::Acquire) {
            return Err("report channel lost");
        }
        if !matches!(result, Ok(Update::Idle | Update::Waiting(_))) {
            self.cancelled.store(true, Ordering::Release);
        }
        result
    }
    fn drain(&mut self) -> Check<Update> {
        let mut changed = false;
        loop {
            if self.remaining().is_zero() {
                return Err("report timeout");
            }
            match self.incoming.try_recv() {
                Ok(Event::Visited(count)) => {
                    if count <= self.preview.visited || count > 3 * crate::scan::MAX_ENTRIES {
                        return Err("invalid progress count");
                    }
                    self.preview.slow_start = false;
                    self.preview.visited = count;
                    changed = true;
                }
                Ok(Event::Change(change)) => {
                    self.preview.slow_start = false;
                    self.preview.apply(change)?;
                    changed = true;
                }
                Ok(Event::Done(result)) => {
                    return match result {
                        Ok(Outcome::Full(snapshot)) if self.preview.matches(&snapshot) => {
                            Ok(Update::Ready(snapshot))
                        }
                        Ok(Outcome::Summary(rows)) if self.preview.rows == rows.map(|r| r.size) => {
                            Ok(Update::Summary(rows))
                        }
                        Ok(_) => Err("progress mismatch"),
                        Err(reason) => Ok(Update::Stopped(reason)),
                    };
                }
                Err(TryRecvError::Empty) => {
                    if self.preview == Preview::default() && self.started.elapsed() >= FIRST_UPDATE
                    {
                        self.preview.slow_start = true;
                        changed = true;
                    }
                    return Ok(if changed {
                        Update::Waiting(self.preview)
                    } else {
                        Update::Idle
                    });
                }
                Err(TryRecvError::Disconnected) => return Err("report worker stopped"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::Builder;
    fn complete(n: u128) -> Reading {
        Reading {
            size: Size::Complete(n),
            ..Reading::default()
        }
    }
    fn fixture() -> (mpsc::Sender<Event>, Job) {
        let (send, incoming) = mpsc::channel();
        (
            send,
            Job {
                cancelled: Arc::new(AtomicBool::new(false)),
                incoming,
                started: Instant::now(),
                preview: Preview::default(),
            },
        )
    }
    #[test]
    fn slow_start_signals_only_once_and_never_extends_the_deadline() {
        let (send, mut job) = fixture();
        let start = job.started;
        job.started -= FIRST_UPDATE;
        assert!(job.next_wait().is_zero());
        let Ok(Update::Waiting(p)) = job.poll() else {
            panic!()
        };
        assert!(p.slow_start);
        assert_eq!(p.rows, [Size::Pending; 3]);
        assert!(matches!(job.poll(), Ok(Update::Idle)));
        assert!(job.next_wait() > FIRST_UPDATE);
        assert_eq!(job.started, start - FIRST_UPDATE);
        send.send(Event::Visited(1)).unwrap();
        assert!(matches!(job.poll(), Ok(Update::Waiting(p)) if !p.slow_start && p.visited == 1));
        job.started = start - TIMEOUT;
        assert!(matches!(job.poll(), Err("report timeout")));
    }

    #[test]
    fn queued_progress_or_retry_takes_priority_over_slow_start() {
        for event in [
            Event::Visited(1),
            Event::Change(None),
            Event::Change(Some((0, complete(0)))),
        ] {
            let (send, mut job) = fixture();
            job.started -= FIRST_UPDATE;
            send.send(event).unwrap();
            assert!(matches!(job.poll(), Ok(Update::Waiting(p)) if !p.slow_start));
            assert!(job.next_wait() > FIRST_UPDATE);
            assert!(matches!(job.poll(), Ok(Update::Idle)));
        }
        let (send, mut job) = fixture();
        job.started -= FIRST_UPDATE;
        send.send(Event::Done(Err("cancelled"))).unwrap();
        assert!(matches!(job.poll(), Ok(Update::Stopped("cancelled"))));
    }

    #[test]
    fn frequent_counts_leave_space_for_every_row_and_the_final_result() {
        let mut pace = Pace::default();
        let (send, _receive) = mpsc::sync_channel(CAPACITY);
        let mut pulses = 0;
        for ms in 0..=TIMEOUT.as_millis() as u64 + 1 {
            if pace.due(Duration::from_millis(ms)) {
                pulses += 1;
                send.try_send(Event::Visited(pulses * 256)).unwrap();
            }
        }
        assert_eq!(pulses as usize, COUNT_EVENTS - 1);
        for pass in 0..ATTEMPTS {
            if pass != 0 {
                send.try_send(Event::Change(None)).unwrap();
            }
            for i in 0..3 {
                send.try_send(Event::Change(Some((i, complete(0)))))
                    .unwrap();
            }
        }
        send.try_send(Event::Done(Builder::lab().finish_report([complete(0); 3])))
            .unwrap();
    }

    #[test]
    fn a_new_attempt_retracts_the_previous_count_and_all_sizes() {
        let (send, mut job) = fixture();
        send.send(Event::Visited(50_176)).unwrap();
        send.send(Event::Change(Some((0, complete(100))))).unwrap();
        let Update::Waiting(p) = job.poll().unwrap() else {
            panic!()
        };
        assert_eq!(p.visited, 50_176);
        assert_eq!(p.rows[1], Size::Pending);
        send.send(Event::Change(None)).unwrap();
        send.send(Event::Visited(256)).unwrap();
        let Update::Waiting(p) = job.poll().unwrap() else {
            panic!()
        };
        assert_eq!(p.attempt, 2);
        assert_eq!(p.visited, 256);
        assert_eq!(p.rows, [Size::Pending; 3]);
    }

    #[test]
    fn counts_cannot_replace_the_final_rows_or_move_backwards() {
        for bad in [0, 256, 512, 3 * crate::scan::MAX_ENTRIES + 1] {
            let (send, mut job) = fixture();
            send.send(Event::Visited(512)).unwrap();
            send.send(Event::Visited(bad)).unwrap();
            assert!(matches!(job.poll(), Err("invalid progress count")));
        }
        let (send, mut job) = fixture();
        send.send(Event::Visited(101_000)).unwrap();
        send.send(Event::Done(Builder::lab().finish_report([complete(0); 3])))
            .unwrap();
        assert!(matches!(job.poll(), Err("progress mismatch")));
    }

    #[test]
    fn small_row_arrives_before_its_neighbours() {
        let (send, mut job) = fixture();
        send.send(Event::Change(Some((1, complete(45))))).unwrap();
        let Update::Waiting(p) = job.poll().unwrap() else {
            panic!()
        };
        assert_eq!(p.rows, [Size::Pending, Size::Complete(45), Size::Pending]);
        assert!(matches!(job.poll(), Ok(Update::Idle)));
    }
    #[test]
    fn revoke_before_paint_and_reject_duplicate() {
        let (send, mut job) = fixture();
        for change in [Some((0, complete(77))), None, Some((2, complete(0)))] {
            send.send(Event::Change(change)).unwrap();
        }
        let Update::Waiting(p) = job.poll().unwrap() else {
            panic!()
        };
        assert_eq!(p.attempt, 2);
        assert_eq!(p.rows, [Size::Pending, Size::Pending, Size::Complete(0)]);
        send.send(Event::Change(Some((2, complete(0))))).unwrap();
        assert!(job.poll().is_err());
    }
    #[test]
    fn disagreeing_final_snapshot_cannot_replace_rows() {
        let (send, mut job) = fixture();
        for i in 0..3 {
            send.send(Event::Change(Some((i, complete(77))))).unwrap();
        }
        send.send(Event::Done(Builder::lab().finish_report([complete(0); 3])))
            .unwrap();
        assert!(matches!(job.poll(), Err("progress mismatch")));
    }
    #[test]
    fn dropping_a_report_only_cancels_its_own_worker() {
        let (_, prior) = fixture();
        let token = Arc::clone(&prior.cancelled);
        let (_, next) = fixture();
        assert!(!token.load(Ordering::Acquire));
        drop(prior);
        assert!(token.load(Ordering::Acquire));
        assert!(!next.cancelled.load(Ordering::Acquire));
    }

    #[test]
    fn cancelled_worker_cannot_wake_ui_with_late_rows_or_snapshot() {
        let (send, wake) = mpsc::channel();
        let job = Job::start(
            |_, emit, stop, _| {
                let started = Instant::now();
                while !stop.load(Ordering::Acquire) && started.elapsed() < Duration::from_secs(2) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                for slot in 0..3 {
                    emit(Some((slot, complete(0))));
                }
                Builder::lab().finish_report([complete(0); 3])
            },
            Schedule::default(),
            move || send.send(()).unwrap(),
        )
        .unwrap();
        drop(job);
        assert_eq!(
            wake.recv_timeout(Duration::from_secs(4)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn expiry_and_worker_loss_are_terminal() {
        let (send, mut job) = fixture();
        send.send(Event::Change(Some((0, complete(8))))).unwrap();
        job.started -= TIMEOUT;
        assert!(matches!(job.poll(), Err("report timeout")));
        assert!(job.cancelled.load(Ordering::Acquire));
        let (send, mut job) = fixture();
        drop(send);
        assert!(matches!(job.poll(), Err("report worker stopped")));
    }
    #[test]
    fn all_attempts_fit_without_waiting_for_the_window() {
        let (done, wake) = mpsc::channel();
        let mut job = Job::start(
            |_, emit, _, _| {
                for n in [12, 7, 0] {
                    for i in 0..3 {
                        emit(Some((i, complete(n))));
                    }
                    if n != 0 {
                        emit(None);
                    }
                }
                Builder::lab().finish_report([complete(0); 3])
            },
            Schedule::default(),
            move || {
                let _ = done.send(());
            },
        )
        .unwrap();
        for _ in 0..12 {
            wake.recv_timeout(Duration::from_secs(3)).unwrap();
        }
        assert!(matches!(job.poll(), Ok(Update::Ready(_))));
    }

    #[test]
    fn stopped_job_revokes_every_preview() {
        let (send, mut job) = fixture();
        send.send(Event::Change(Some((1, complete(700))))).unwrap();
        send.send(Event::Done(Err("access denied"))).unwrap();
        assert!(matches!(job.poll(), Ok(Update::Stopped("access denied"))));
    }
    #[test]
    fn summary_must_match_last_pass_and_never_opens_a_tree() {
        let mut rows = [complete(0); 3];
        rows[0] = Reading {
            size: Size::Partial(0),
            visited: 1,
            skipped: 1,
            ..Reading::default()
        };
        for mismatch in [true, false] {
            let (send, mut job) = fixture();
            for (i, r) in rows.iter().enumerate() {
                send.send(Event::Change(Some((
                    i,
                    if mismatch { complete(0) } else { *r },
                ))))
                .unwrap();
            }
            send.send(Event::Done(Builder::lab().finish_report(rows)))
                .unwrap();
            if mismatch {
                assert!(job.poll().is_err());
            } else {
                assert!(matches!(job.poll(), Ok(Update::Summary(_))));
            }
        }
    }

    #[test]
    fn terminal_result_or_error_cannot_be_followed_by_another_snapshot() {
        for failed in [false, true] {
            let (send, mut job) = fixture();
            if failed {
                send.send(Event::Change(Some((3, complete(0))))).unwrap();
            }
            for i in 0..3 {
                send.send(Event::Change(Some((i, complete(0))))).unwrap();
            }
            for _ in 0..2 {
                send.send(Event::Done(Builder::lab().finish_report([complete(0); 3])))
                    .unwrap();
            }
            let first = job.poll();
            if failed {
                assert!(matches!(first, Err("invalid progress slot")));
            } else {
                assert!(matches!(first, Ok(Update::Ready(_))));
            }
            assert!(job.cancelled.load(Ordering::Acquire));
            assert!(matches!(job.poll(), Err("report closed")));
        }
    }

    #[test]
    fn overflow_cancels_the_producer_without_waiting_for_a_free_slot() {
        let (wake, ready) = mpsc::channel();
        let mut job = Job::start(
            |_, emit, stop, _| {
                for _ in 0..=CAPACITY {
                    emit(Some((0, complete(0))));
                }
                assert!(stop.load(Ordering::Acquire));
                Err("overflow")
            },
            Schedule::default(),
            move || {
                let _ = wake.send(());
            },
        )
        .unwrap();
        for _ in 0..=CAPACITY {
            ready.recv_timeout(Duration::from_secs(3)).unwrap();
        }
        assert!(job.cancelled.load(Ordering::Acquire));
        assert!(matches!(job.poll(), Err("report closed")));
    }
}

//! A single report request. Each refresh has a private, bounded channel.
//! Draining the queue before paint coalesces updates and skips revoked rows.
use crate::{
    Size,
    binding::Check,
    scan::Reading,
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
pub type Scan = fn(&mut dyn FnMut(Change), &AtomicBool) -> Check<Outcome>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preview {
    pub rows: [Size; 3],
    pub attempt: usize,
}
impl Default for Preview {
    fn default() -> Self {
        Self {
            rows: [Size::Pending; 3],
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
    pub fn start(scan: Scan, wake: impl Fn() + Send + 'static) -> Check<Self> {
        // Three rows per pass, one reset between passes and one final result.
        let (send, incoming) = mpsc::sync_channel(ATTEMPTS * 4);
        let started = Instant::now();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancelled);
        std::thread::Builder::new()
            .spawn(move || {
                let notify = |message| {
                    if !stop.load(Ordering::Acquire) && send.try_send(message).is_ok() {
                        wake();
                    }
                };
                let result = scan(&mut |change| notify(Event::Change(change)), &stop);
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
    /// Only Idle and Waiting allow another poll. Discard terminal jobs.
    pub fn poll(&mut self) -> Check<Update> {
        let mut changed = false;
        loop {
            if self.remaining().is_zero() {
                self.cancelled.store(true, Ordering::Release);
                return Err("report timeout");
            }
            match self.incoming.try_recv() {
                Ok(Event::Change(change)) => {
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
            |emit, _| {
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
}

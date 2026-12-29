//! A single report request. Each refresh has a private, bounded channel.
//! Draining the queue before paint coalesces updates and skips revoked rows.
use crate::{Size, binding::Check, scan::Reading, snapshot::Snapshot};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

pub const ATTEMPTS: usize = 3;
pub const TIMEOUT: Duration = Duration::from_secs(15);
pub type Change = Option<(usize, Reading)>;
pub type Scan = fn(&mut dyn FnMut(Change)) -> Check<Snapshot>;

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
    Done(Check<Snapshot>),
}
pub enum Update {
    Idle,
    Waiting(Preview),
    Ready(Snapshot),
}
pub struct Job {
    incoming: Receiver<Event>,
    started: Instant,
    preview: Preview,
}
impl Job {
    pub fn start(scan: Scan, wake: impl Fn() + Send + 'static) -> Check<Self> {
        // Three rows per pass, one reset between passes and one final result.
        let (send, incoming) = mpsc::sync_channel(ATTEMPTS * 4);
        let started = Instant::now();
        std::thread::Builder::new()
            .spawn(move || {
                let notify = |message| {
                    if send.try_send(message).is_ok() {
                        wake();
                    }
                };
                let result = scan(&mut |change| notify(Event::Change(change)));
                notify(Event::Done(result));
            })
            .map_err(|_| "report worker")?;
        Ok(Self {
            incoming,
            started,
            preview: Preview::default(),
        })
    }
    pub fn remaining(&self) -> Duration {
        TIMEOUT.saturating_sub(self.started.elapsed())
    }
    /// Discard this job after Ready or Err. A stale response never revives it.
    pub fn poll(&mut self) -> Check<Update> {
        let mut changed = false;
        loop {
            if self.remaining().is_zero() {
                return Err("report timeout");
            }
            match self.incoming.try_recv() {
                Ok(Event::Change(change)) => {
                    self.preview.apply(change)?;
                    changed = true;
                }
                Ok(Event::Done(result)) => {
                    let snapshot = result?;
                    if !self.preview.matches(&snapshot) {
                        return Err("progress mismatch");
                    }
                    return Ok(Update::Ready(snapshot));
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
        send.send(Event::Done(Builder::lab().finish([complete(0); 3])))
            .unwrap();
        assert!(matches!(job.poll(), Err("progress mismatch")));
    }
    #[test]
    fn expiry_and_worker_loss_are_terminal() {
        let (send, mut job) = fixture();
        send.send(Event::Change(Some((0, complete(8))))).unwrap();
        job.started -= TIMEOUT;
        assert!(matches!(job.poll(), Err("report timeout")));
        let (send, mut job) = fixture();
        drop(send);
        assert!(matches!(job.poll(), Err("report worker stopped")));
    }
    #[test]
    fn all_attempts_fit_without_waiting_for_the_window() {
        let (done, wake) = mpsc::channel();
        let mut job = Job::start(
            |emit| {
                for n in [12, 7, 0] {
                    for i in 0..3 {
                        emit(Some((i, complete(n))));
                    }
                    if n != 0 {
                        emit(None);
                    }
                }
                Builder::lab().finish([complete(0); 3])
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
}

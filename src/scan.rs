//! Single-worker, cooperative scheduling for the lab. No paths, threads or I/O.
use crate::Size;
use std::time::Duration;

#[derive(Debug, Clone, Copy)]
pub enum Step {
    Bytes(u64),
    Enter,
    Skip,
    HardLink,
    ChildDenied,
    RootDenied,
    /// Only a confirmed end of enumeration can produce a complete size.
    End,
    Limit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    pub size: Size,
    pub visited: u32,
    pub skipped: u32,
    pub denied: u32,
    pub hard_links: u32,
}
impl Default for Reading {
    fn default() -> Self {
        Self {
            size: Size::Pending,
            visited: 0,
            skipped: 0,
            denied: 0,
            hard_links: 0,
        }
    }
}

pub const MAX_ENTRIES: u32 = 10_000;
pub const MAX_DEPTH: usize = 24;
const FIRST: u32 = 128;
const LATER: u32 = 1024;

/// Each callback advances an independent directory cursor by at most one entry.
/// Revocation aborts the whole batch. A local limit cannot publish a false sum.
pub fn run<const N: usize, E>(
    mut valid: impl FnMut() -> Result<(), E>,
    mut advance: impl FnMut(usize) -> Result<Step, E>,
    mut ready: impl FnMut(usize, Reading),
) -> Result<[Reading; N], E> {
    let mut rows = [Reading::default(); N];
    let mut bytes = [0u128; N];
    let mut remaining = N;
    let mut quantum = FIRST;
    while remaining > 0 {
        for (index, row) in rows.iter_mut().enumerate() {
            if row.size != Size::Pending {
                continue;
            }
            for _ in 0..quantum {
                valid()?;
                let step = advance(index)?;
                match step {
                    Step::End => {
                        row.size = if row.skipped == 0 {
                            Size::Complete(bytes[index])
                        } else {
                            Size::Partial(bytes[index])
                        }
                    }
                    Step::RootDenied => row.size = Size::Denied,
                    Step::Limit => row.size = Size::Limited,
                    _ if row.visited >= MAX_ENTRIES => row.size = Size::Limited,
                    _ => {
                        row.visited += 1;
                        match step {
                            Step::Bytes(n) => {
                                // The entry cap also bounds the sum below 2^78.
                                bytes[index] += u128::from(n);
                            }
                            Step::Skip => row.skipped += 1,
                            Step::HardLink => {
                                row.hard_links += 1;
                                row.skipped += 1;
                            }
                            Step::ChildDenied => {
                                row.denied += 1;
                                row.skipped += 1;
                            }
                            _ => {}
                        }
                        continue;
                    }
                }
                valid()?;
                ready(index, *row);
                remaining -= 1;
                break;
            }
        }
        quantum = LATER;
    }
    valid()?;
    Ok(rows)
}

/// Tied to a live, continuously observed lab root. The owner discards the
/// whole cache on any signal, loss of subscription, or failed identity check.
#[derive(Debug, Default)]
pub struct Cache<const N: usize> {
    saved: Option<(Duration, [Reading; N])>,
}
impl<const N: usize> Cache<N> {
    pub fn save(&mut self, started: Duration, rows: [Reading; N]) {
        self.saved = rows
            .iter()
            .all(|r| {
                matches!(r.size, Size::Complete(_))
                    && r.skipped == 0
                    && r.denied == 0
                    && r.hard_links == 0
            })
            .then_some((started, rows));
    }
    pub fn get(&mut self, now: Duration, still_valid: bool) -> Option<[Reading; N]> {
        let (start, rows) = self.saved?;
        if still_valid
            && now
                .checked_sub(start)
                .is_some_and(|age| age < Duration::from_secs(60))
        {
            return Some(rows);
        }
        self.saved = None;
        None
    }
}

//! Single-worker, cooperative scheduling for the lab. No paths, threads or I/O.
use crate::Size;
use std::time::Duration;

#[derive(Debug, Clone, Copy)]
pub enum Step {
    /// The first page alone fills the initial turn. Keep the cursor intact.
    Defer,
    Bytes(u64),
    Enter,
    Skip,
    /// Count this name once. Other names may be outside the watch.
    HardLink(u64),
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
    /// Counted names of multiply linked files, never a subset of skipped.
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

pub const MAX_ENTRIES: u32 = 131_072;
pub const MAX_DEPTH: usize = 24;

/// Lab schedules share cursors, limits and the mandatory end-of-directory check.
#[derive(Clone, Copy, Debug, Default)]
pub enum Schedule {
    Baseline,
    ShortStart,
    #[default]
    ThreeWay,
    /// Hints affect only the initial three turns. Every slot is scanned anew.
    Refresh([bool; 3]),
}

pub const FIRST_TURN: u32 = 32;

impl Schedule {
    /// A slow metadata open AND close can precede a slow listing on NTFS.
    /// Rank only the first turns. Do not infer folder sizes from latency.
    pub fn after_discovery(costs: [(Duration, Duration); 3]) -> Self {
        const SLOW: Duration = Duration::from_millis(10);
        let early = costs.map(|(open, close)| open < SLOW || close < SLOW);
        // Keep the normal plan if the stable partition would change nothing.
        if early.windows(2).any(|p| !p[0] && p[1]) {
            Self::Refresh(early)
        } else {
            Self::ThreeWay
        }
    }

    pub(crate) fn after_complete(rows: [Reading; 3]) -> Self {
        // A directory needs one more step to confirm the end.
        Self::Refresh(rows.map(|row| row.visited < FIRST_TURN))
    }
}

/// Each callback advances an independent directory cursor by at most one entry.
/// Revocation aborts the whole batch. A local limit cannot publish a false sum.
pub fn run<const N: usize, E>(
    valid: impl FnMut() -> Result<(), E>,
    advance: impl FnMut(usize) -> Result<Step, E>,
    ready: impl FnMut(usize, Reading),
) -> Result<[Reading; N], E> {
    run_with(Schedule::default(), valid, advance, ready)
}

pub fn run_with<const N: usize, E>(
    schedule: Schedule,
    mut valid: impl FnMut() -> Result<(), E>,
    mut advance: impl FnMut(usize) -> Result<Step, E>,
    mut ready: impl FnMut(usize, Reading),
) -> Result<[Reading; N], E> {
    let mut rows = [Reading::default(); N];
    let mut bytes = [0u128; N];
    let mut remaining = N;
    // Keep the 128-step prefix per slot. Let the branches preferred by a
    // discovery or refresh hint go first. A stale hint can neither skip a branch nor
    // extend its turn. All checks, rows and callbacks use original slots.
    let mut order = [0, 1, 2];
    if let Schedule::Refresh(short) = schedule {
        order.sort_unstable_by_key(|&slot| (!short[slot], slot));
    }
    let rest = 128 - FIRST_TURN;
    let triple = [
        (order[0], FIRST_TURN),
        (order[1], FIRST_TURN),
        (order[2], FIRST_TURN),
        (1, rest),
        (0, rest),
        (2, rest),
    ];
    let (prefix, start): (&[(usize, u32)], usize) = match schedule {
        Schedule::ThreeWay | Schedule::Refresh(_) if N >= 3 => (&triple, 3),
        Schedule::ThreeWay | Schedule::Refresh(_) | Schedule::ShortStart if N >= 2 => {
            (&[(0, FIRST_TURN), (1, 128), (0, rest)], 2)
        }
        _ => (&[], 0),
    };
    let turns = prefix
        .iter()
        .copied()
        .chain((start..N).map(|i| (i, 128)))
        .chain((0..N).cycle().map(|i| (i, 1024)));
    for (index, quantum) in turns {
        if remaining == 0 {
            break;
        }
        let row = &mut rows[index];
        if row.size != Size::Pending {
            continue;
        }
        // The only turn that may yield without consuming an entry is the
        // initial one. Give that slot its full allowance on the second turn.
        let quantum = if quantum == rest && row.visited == 0 {
            128
        } else {
            quantum
        };
        for _ in 0..quantum {
            valid()?;
            let step = advance(index)?;
            match step {
                Step::Defer if quantum == FIRST_TURN && row.visited == 0 => break,
                Step::Defer => row.size = Size::Limited,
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
                        Step::Bytes(n) | Step::HardLink(n) => {
                            // The entry cap also bounds the sum below 2^81.
                            bytes[index] += u128::from(n);
                            row.hard_links += u32::from(matches!(step, Step::HardLink(_)));
                        }
                        Step::Skip => row.skipped += 1,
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
    pub fn eligible(rows: &[Reading; N]) -> bool {
        // An external alias can change without notifying the watched tree.
        rows.iter().all(|r| {
            matches!(r.size, Size::Complete(_))
                && r.skipped == 0
                && r.denied == 0
                && r.hard_links == 0
        })
    }
    pub fn save(&mut self, started: Duration, rows: [Reading; N]) {
        self.saved = Self::eligible(&rows).then_some((started, rows));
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

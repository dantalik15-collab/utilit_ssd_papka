//! One pre-validated Explorer view. Slots belong to a membership revision,
//! never to screen positions. Viewport changes need no recalculation.
#![forbid(unsafe_code)]

pub mod binding;
pub mod cpu;
pub mod lab;
pub mod label;
pub mod overlay;
pub mod progress;
pub mod records;
pub mod scan;
pub mod snapshot;
pub mod source;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Size {
    Pending,
    Complete(u128),
    Partial(u128),
    Denied,
    Skipped,
    Snapshot(u128),
    Failed,
    Limited,
    Changed,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Ru,
    En,
}

pub fn format_bytes(bytes: u128, language: Language) -> String {
    ByteSize(bytes, language).to_string()
}

pub struct ByteSize(pub u128, pub Language);
impl std::fmt::Display for ByteSize {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self(bytes, language) = *self;
        let (units, sep) = match language {
            Language::Ru => (["Б", "КиБ", "МиБ", "ГиБ", "ТиБ", "ПиБ"], ','),
            Language::En => (["B", "KiB", "MiB", "GiB", "TiB", "PiB"], '.'),
        };
        let mut unit = 0;
        let mut divisor = 1;
        while unit + 1 < units.len() && bytes >= divisor * 1024 {
            divisor *= 1024;
            unit += 1;
        }
        let mut whole = bytes / divisor;
        let mut frac = (bytes % divisor * 10 + divisor / 2) / divisor;
        if frac == 10 {
            frac = 0;
            whole += 1;
            if whole == 1024 && unit + 1 < units.len() {
                unit += 1;
                whole = 1;
            }
        }
        if frac == 0 {
            write!(out, "{whole} {}", units[unit])
        } else {
            write!(out, "{whole}{sep}{frac} {}", units[unit])
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bar {
    pub pixels: u32,
    pub approximate: bool,
}

// Exact nearest pixel, including for values near u128::MAX.
fn pixels(part: u128, total: u128, width: u32) -> u32 {
    if total == 0 || part == 0 {
        return 0;
    }
    if part == total {
        return width;
    }
    let (q, r) = if let Some(n) = part.checked_mul(width.into()) {
        ((n / total) as u32, n % total)
    } else {
        // Long multiplication modulo total. Both addends are below total.
        let add = |a: u128, b: u128| {
            if a >= total - b {
                (1, a - (total - b))
            } else {
                (0, a + b)
            }
        };
        let (mut q, mut r) = (0u32, 0);
        for i in (0..32).rev() {
            let (carry, x) = add(r, r);
            q = q * 2 + carry;
            r = x;
            if width & (1 << i) != 0 {
                let (carry, x) = add(r, part);
                q += carry;
                r = x;
            }
        }
        (q, r)
    };
    q + u32::from(r >= total - r)
}

#[derive(Debug, Clone, Copy)]
pub struct Ticket {
    revision: u64,
    index: usize,
    attempt: u64,
}

pub struct Level {
    revision: u64,
    rows: Vec<(u64, Size)>,
    pending: usize,
    complete: usize,
    snapshots: usize,
    sum: Option<u128>,
}

impl Level {
    /// Caller supplies a fresh revision per verified set of immediate folders.
    /// Budget only covers row payload. The caller budgets all views and indexes together.
    pub fn try_new(revision: u64, count: usize, budget: usize) -> Option<Self> {
        let row_bytes = size_of::<(u64, Size)>();
        if count.checked_mul(row_bytes)? > budget {
            return None;
        }
        let mut rows = Vec::new();
        rows.try_reserve_exact(count).ok()?;
        if rows.capacity().checked_mul(row_bytes)? > budget {
            return None;
        }
        rows.resize(count, (0, Size::Pending));
        Some(Self {
            revision,
            rows,
            pending: count,
            complete: 0,
            snapshots: 0,
            sum: Some(0),
        })
    }
    pub fn size(&self, index: usize) -> Option<Size> {
        self.rows.get(index).map(|row| row.1)
    }
    pub fn ticket(&self, index: usize) -> Option<Ticket> {
        let &(attempt, state) = self.rows.get(index)?;
        (state == Size::Pending).then_some(Ticket {
            revision: self.revision,
            index,
            attempt,
        })
    }
    /// Constant-time delivery. Late and duplicate replies have no effect.
    pub fn accept(&mut self, ticket: Ticket, result: Size) -> bool {
        let Some(row) = self.rows.get_mut(ticket.index) else {
            return false;
        };
        if self.revision != ticket.revision
            || *row != (ticket.attempt, Size::Pending)
            || result == Size::Pending
        {
            return false;
        }
        self.pending -= 1;
        match result {
            Size::Complete(bytes) => {
                self.complete += 1;
                self.sum = self.sum.and_then(|s| s.checked_add(bytes));
            }
            Size::Snapshot(_) => self.snapshots += 1,
            _ => {}
        }
        row.1 = result;
        true
    }
    /// Supersede just this measurement. Rebuild the level on counter exhaustion.
    pub fn invalidate(&mut self, index: usize) -> Option<Ticket> {
        let row = self.rows.get_mut(index)?;
        let attempt = row.0.checked_add(1)?;
        match row.1 {
            Size::Complete(bytes) => {
                self.complete -= 1;
                self.sum = self.sum.and_then(|s| s.checked_sub(bytes));
            }
            Size::Snapshot(_) => self.snapshots -= 1,
            Size::Pending => self.pending -= 1,
            _ => {}
        }
        *row = (attempt, Size::Pending);
        self.pending += 1;
        self.ticket(index)
    }
    pub fn overflowed(&self) -> bool {
        self.sum.is_none()
    }
    pub fn bar(&self, index: usize, width: u32) -> Option<Bar> {
        let Size::Complete(bytes) = self.size(index)? else {
            return None;
        };
        let approximate = self.complete != self.rows.len();
        if self.pending != 0 || self.snapshots != 0 || (approximate && self.complete < 2) {
            return None;
        }
        Some(Bar {
            pixels: pixels(bytes, self.sum?, width),
            approximate,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_rounding() {
        for d in 1..160u128 {
            for n in 0..=d {
                for w in [0, 1, 7, 48, 112, 448, u32::MAX] {
                    let scale = u128::MAX / d;
                    assert_eq!(
                        pixels(n * scale, d * scale, w),
                        ((n * u128::from(w) * 2 + d) / (2 * d)) as u32
                    );
                }
            }
        }
    }
}

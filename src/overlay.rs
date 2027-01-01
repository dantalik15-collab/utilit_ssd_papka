//! Geometry and freshness for the opt-in lab overlay. No native handles
//! are dereferenced here. All coordinates are physical screen pixels.
use crate::binding::{Bounds, Check, MAX_AGE};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Frame {
    pub level: crate::lab::LabLevel,
    pub window: isize,
    pub pid: u32,
    pub born: u64,
    pub rect: Bounds,
    pub view: isize,
    pub viewport: Bounds,
    pub dpi: u32,
    pub cells: [Bounds; 3],
    pub row_spans: [(i32, i32); 3],
}

#[derive(Clone, Copy, Debug)]
pub struct Plan {
    pub strip: Bounds,
    pub width: i32,
    pub height: i32,
    pub padding: i32,
    pub track: i32,
    pub thickness: i32,
}

impl Frame {
    /// The hover highlight can cover more vertical space than System.Size.
    /// Use the full viewport width, even on the opposite side of the row.
    pub fn pointer_over_rows(&self, x: i32, y: i32) -> bool {
        (self.viewport.left..self.viewport.right).contains(&x)
            && self
                .row_spans
                .iter()
                .any(|&(top, bottom)| (top..bottom).contains(&y))
    }

    pub fn plan(&self, text_width: i32, text_height: i32) -> Check<Plan> {
        if !(96..=480).contains(&self.dpi)
            || !self.rect.contains(self.viewport)
            || text_width <= 0
            || text_height <= 0
        {
            return Err("unsupported display or font");
        }
        let dip = |n: i32| (n * self.dpi as i32 + 48) / 96;
        let mut strip = self.cells[0];
        let thickness = dip(6);
        for (i, &cell) in self.cells.iter().enumerate() {
            let (top, bottom) = self.row_spans[i];
            if !self.viewport.contains(cell)
                || top < self.viewport.top
                || bottom > self.viewport.bottom
                || top > cell.top
                || bottom < cell.bottom
                || self.row_spans[..i]
                    .iter()
                    .any(|&(a, b)| top < b && a < bottom)
                || cell.left != strip.left
                || cell.right != strip.right
                || cell.bottom.saturating_sub(cell.top) < text_height.max(thickness)
                || self.cells[..i].iter().any(|other| !other.outside(cell))
            {
                return Err("clipped or overlapping rows");
            }
            strip.top = strip.top.min(cell.top);
            strip.bottom = strip.bottom.max(cell.bottom);
        }
        let width = strip.right.saturating_sub(strip.left);
        let height = strip.bottom.saturating_sub(strip.top);
        if width > 2048 || height > 1024 || width * height > 262144 {
            return Err("overlay exceeds bitmap budget");
        }
        let padding = dip(4);
        if text_width > width - 2 * padding {
            return Err("widen Size column");
        }
        let available = width - 2 * padding - text_width - dip(8);
        let track = if available >= dip(48) {
            available.min(dip(112))
        } else {
            0
        };
        Ok(Plan {
            strip,
            width,
            height,
            padding,
            track,
            thickness,
        })
    }
}

/// A renewal cannot revive an expired overlay. Callers drop the layer on
/// any error. Both timestamps are relative to the same monotonic origin.
pub fn renew(
    previous: &Frame,
    next: &Frame,
    old_start: Duration,
    new_start: Duration,
    now: Duration,
) -> Check<()> {
    if previous != next || new_start <= old_start || now < new_start || now - old_start >= MAX_AGE {
        return Err("overlay changed or expired");
    }
    Ok(())
}

/// Stop waiting before the hard geometry expiry. The remaining 60 ms
/// cover timer rounding, delayed dispatch, destruction and composition.
pub const CLOSE_AFTER: Duration = MAX_AGE.saturating_sub(Duration::from_millis(60));

/// Measured request-to-delivery time includes the message-loop wakeup.
/// Preserve room for another response and scheduling jitter. Never use
/// this estimate to extend the hard expiry or queue overlapping work.
pub fn refresh_after(cost: Duration) -> Duration {
    CLOSE_AFTER
        .saturating_sub(cost)
        .saturating_sub(Duration::from_millis(65))
        .clamp(Duration::from_millis(250), Duration::from_millis(350))
}

/// Budget for the one-shot Windows overlay, in whole milliseconds. Zero
/// means the trial is over, never a request to poll. Leave time to tear down
/// the popup even if the kernel rounds the timeout to the next clock tick.
pub fn next_wait(now: Duration, last: Duration, refresh: Option<Duration>) -> Check<u32> {
    const TRIAL: Duration = Duration::from_secs(6);
    let age = now.checked_sub(last).ok_or("invalid capture time")?;
    let left = CLOSE_AFTER.saturating_sub(age).as_millis();
    if left == 0 {
        return Err("geometry expired");
    }
    let trial = TRIAL.saturating_sub(now).as_millis();
    let mut wait = left.min(trial).min(25);
    if let Some(interval) = refresh {
        // A refresh already due waits at most one tick. Never spin on a
        // fractional millisecond or wake for an overlapping request.
        wait = wait.min(interval.saturating_sub(age).as_millis().max(1));
    }
    Ok(wait as u32)
}

/// Shared by the disposable popup and the off-screen delivery test. A new
/// measurement never extends the original geometry deadline. False means
/// the six-second trial ended normally, so the caller must discard the frame.
pub fn renew_layer(
    previous: &Frame,
    next: &Frame,
    old_start: Duration,
    new_start: Duration,
    now: Duration,
) -> Check<bool> {
    if next_wait(now, old_start, None)? == 0 {
        return Ok(false);
    }
    renew(previous, next, old_start, new_start, now)?;
    Ok(true)
}

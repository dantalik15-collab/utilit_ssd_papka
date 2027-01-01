//! One fixed lab view per private channel. No file names, commands, handles,
//! screen positions or heap allocation. Session IDs correlate, not authenticate.
//! A packet carries historical measurements, never permission to draw on Explorer.
use super::{Check, IndicatorSource, LabLevel, Snapshot};
use std::time::{Duration, Instant};

pub const REQUEST: usize = 48;
pub const RESPONSE: usize = REQUEST + 3 * 16;
pub const LIMIT: Duration = Duration::from_secs(3);
// Each direction has its own tag. The receipt and final approval echo
// the entire 96-byte measurement so that different totals cannot be mixed.
const READY: u8 = 3;
const APPROVED: u8 = 4;
const MAX_BRANCH: u128 = crate::scan::MAX_ENTRIES as u128 * i64::MAX as u128;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Request {
    session: u64,
    sequence: u64,
    level: LabLevel,
}

impl Request {
    fn header(self, reply: bool) -> Check<[u8; REQUEST]> {
        let mut out = [0; REQUEST];
        out[..4].copy_from_slice(b"FML1");
        out[4] = if reply { 2 } else { 1 };
        out[5] = self.level.depth();
        let len = if reply { RESPONSE } else { REQUEST };
        out[6..8].copy_from_slice(&(len as u16).to_le_bytes());
        let build = option_env!("CARGO_PKG_VERSION")
            .ok_or("missing build")?
            .as_bytes();
        if build.is_empty() || build.len() > 24 {
            return Err("invalid build");
        }
        out[8..8 + build.len()].copy_from_slice(build);
        out[32..40].copy_from_slice(&self.session.to_le_bytes());
        out[40..48].copy_from_slice(&self.sequence.to_le_bytes());
        Ok(out)
    }

    pub fn encode(self) -> Check<[u8; REQUEST]> {
        self.header(false)
    }

    // Require canonical padding, role, build and exact framing in either direction.
    fn parse(bytes: &[u8], reply: bool) -> Check<Self> {
        if bytes.len() != if reply { RESPONSE } else { REQUEST } {
            return Err("message length");
        }
        let request = Self {
            session: u64::from_le_bytes(bytes[32..40].try_into().map_err(|_| "session")?),
            sequence: u64::from_le_bytes(bytes[40..48].try_into().map_err(|_| "sequence")?),
            level: LabLevel::new(bytes[5])?,
        };
        if request.session == 0
            || request.sequence == 0
            || bytes[..REQUEST] != request.header(reply)?
        {
            return Err("message header");
        }
        Ok(request)
    }

    pub fn decode(bytes: &[u8]) -> Check<Self> {
        Self::parse(bytes, false)
    }

    /// The caller checks this request before scanning the fixed fixture.
    /// Only a complete snapshot has a navigable membership tree.
    pub fn reply(self, snapshot: &Snapshot) -> Check<[u8; RESPONSE]> {
        let sizes = IndicatorSource::Snapshot(self.level, snapshot)
            .bind(self.level)?
            .bytes();
        self.measurement(sizes)
    }

    fn measurement(self, sizes: [u128; 3]) -> Check<[u8; RESPONSE]> {
        let mut out = [0; RESPONSE];
        out[..REQUEST].copy_from_slice(&self.header(true)?);
        for (dst, size) in out[REQUEST..].as_chunks_mut::<16>().0.iter_mut().zip(sizes) {
            if size > MAX_BRANCH {
                return Err("lab allocation limit");
            }
            dst.copy_from_slice(&size.to_le_bytes());
        }
        Ok(out)
    }

    /// Keep the returned bytes private until the watched scan finishes
    /// successfully. Only the exact prepared measurement can be approved.
    pub fn approval(self, sent: &[u8; RESPONSE], receipt: &[u8]) -> Check<[u8; RESPONSE]> {
        let mut expected = *sent;
        if expected[..REQUEST] != self.header(true)? {
            return Err("unrelated measurement");
        }
        expected[4] = READY;
        if receipt != expected {
            return Err("wrong measurement receipt");
        }
        expected[4] = APPROVED;
        Ok(expected)
    }
}

/// Borrowed for drawing. The final publication consumes the pending request.
pub struct Prepared {
    request: Request,
    sizes: [u128; 3],
}

impl Prepared {
    /// Return only after rasterization into a private, unpublished buffer.
    pub fn receipt(&self) -> Check<[u8; RESPONSE]> {
        let mut bytes = self.request.measurement(self.sizes)?;
        bytes[4] = READY;
        Ok(bytes)
    }

    pub(super) fn for_level(&self, level: LabLevel) -> Check<[u128; 3]> {
        if self.request.level != level {
            return Err("wrong measurement parent");
        }
        Ok(self.sizes)
    }
}

struct Pending {
    request: Request,
    start: Instant,
    staged: Option<(Instant, [u128; 3])>,
}

/// One outstanding request. Use a fresh session per helper, and begin again
/// on every navigation or refresh, including a return to the same level.
pub struct Inbox {
    session: u64,
    sequence: u64,
    pending: Option<Pending>,
}

impl Inbox {
    pub fn new(session: u64) -> Check<Self> {
        if session == 0 {
            return Err("empty session");
        }
        Ok(Self {
            session,
            sequence: 0,
            pending: None,
        })
    }

    pub fn cancel(&mut self) {
        self.pending = None;
    }

    pub fn begin(&mut self, level: LabLevel, now: Instant) -> Check<Request> {
        self.cancel();
        if self.session == 0 {
            return Err("channel closed");
        }
        self.sequence = self.sequence.checked_add(1).ok_or("sequence exhausted")?;
        let request = Request {
            session: self.session,
            sequence: self.sequence,
            level,
        };
        self.pending = Some(Pending {
            request,
            start: now,
            staged: None,
        });
        Ok(request)
    }

    /// Out-of-date valid replies must not consume a newer request. A broken
    /// frame poisons this channel, including any already prepared result.
    pub fn stage(&mut self, bytes: &[u8], now: Instant) -> Check<Option<Prepared>> {
        let result = self.read(bytes, now);
        if result.is_err() {
            self.cancel();
            self.session = 0;
        }
        result
    }

    fn read(&mut self, bytes: &[u8], now: Instant) -> Check<Option<Prepared>> {
        let request = Request::parse(bytes, true)?;
        if request.session != self.session || request.sequence > self.sequence {
            return Err("unexpected session or request");
        }
        let mut sizes = [0; 3];
        for (size, field) in sizes.iter_mut().zip(bytes[REQUEST..].as_chunks::<16>().0) {
            *size = u128::from_le_bytes(*field);
            if *size > MAX_BRANCH {
                return Err("lab allocation limit");
            }
        }
        let Some(active) = &mut self.pending else {
            return Ok(None);
        };
        if request.sequence < active.request.sequence {
            return Ok(None);
        }
        if request != active.request {
            return Err("unexpected level");
        }
        if !fresh(active.start, now) {
            self.cancel();
            return Ok(None);
        }
        if let Some((received, original)) = active.staged {
            if sizes != original || now < received {
                return Err("conflicting measurement");
            }
            return Ok(None);
        }
        active.staged = Some((now, sizes));
        Ok(Some(Prepared { request, sizes }))
    }

    /// Call in the submission callback, after rasterization and the external
    /// geometry checks. A discarded old surface cannot revoke its successor.
    pub fn commit(
        &mut self,
        frame: &Prepared,
        approval: &[u8],
        level: LabLevel,
        now: Instant,
    ) -> Check<()> {
        let active = self.pending.as_ref().ok_or("no current request")?;
        if active.request != frame.request {
            return Err("superseded result");
        }
        let (received, sizes) = active.staged.ok_or("no staged measurement")?;
        let valid = active.request.level == level && received <= now && fresh(active.start, now);
        self.cancel();
        let mut expected = frame.request.measurement(sizes)?;
        expected[4] = APPROVED;
        if sizes != frame.sizes || approval != expected {
            self.session = 0;
            return Err("invalid measurement approval");
        }
        if !valid {
            return Err("view changed or expired");
        }
        Ok(())
    }
}

fn fresh(start: Instant, now: Instant) -> bool {
    now.checked_duration_since(start)
        .is_some_and(|age| age < LIMIT)
}

//! One owner per helper role, one operation per process in the lab.
//! Times come from a single monotonic clock that excludes system sleep.
//! Only the owner calls these methods. No OS calls, allocation or polling loop.
use std::time::Duration;

const GRACE: Duration = Duration::from_secs(3);
const BACKOFF: Duration = Duration::from_secs(1);
const WINDOW: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    Shell,
    Scanner,
}

impl Role {
    fn limit(self) -> Duration {
        match self {
            Self::Shell => GRACE,
            Self::Scanner => Duration::from_secs(30),
        }
    }
}

/// Local correlation only. Never accept a ticket provided by the child.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ticket(Role, u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Demand {
    None,
    Automatic,
    Manual,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Wait(Duration),
    Cancel,
    Stop,
    CloseJob,
    Park,
}

#[derive(Clone, Copy)]
enum Phase {
    Ready,
    Retry(Duration),
    Manual,
    Running(Duration),
    Suspended(Duration),
    Cancelling(Duration),
    Stopping(Duration),
    AwaitExit,
}

pub struct Supervisor {
    current: Ticket,
    phase: Phase,
    completed_units: u64,
    timed_out_at: Option<Duration>,
    last_fault: Option<Duration>,
    automatic_retries: u8,
    blocked: bool,
}

impl Supervisor {
    pub fn new(role: Role) -> Self {
        Self {
            current: Ticket(role, 0),
            phase: Phase::Ready,
            completed_units: 0,
            timed_out_at: None,
            last_fault: None,
            automatic_retries: 0,
            blocked: false,
        }
    }

    /// Re-evaluate current demand at launch, including after a retry timer.
    /// No replacement until the owner confirms the previous process exited.
    pub fn start(&mut self, now: Duration, demand: Demand) -> Option<Ticket> {
        if self.blocked || demand == Demand::None {
            return None;
        }
        let next = self.current.1.checked_add(1)?;
        match self.phase {
            Phase::Ready => (),
            Phase::Manual | Phase::Retry(_) if demand == Demand::Manual => (),
            Phase::Retry(at) if now >= at && self.automatic_retries < 2 => {
                self.automatic_retries += 1;
            }
            _ => return None,
        }
        self.current.1 = next;
        self.completed_units = 0;
        self.timed_out_at = None;
        self.phase = Phase::Running(now.saturating_add(self.current.0.limit()));
        Some(self.current)
    }

    /// Permanent for this owner. Use for shutdown or untrusted identity,
    /// protocol or access. The caller must also hide any previous output.
    pub fn block(&mut self) {
        self.blocked = true;
    }

    /// Check again at publication, even if a timer callback has not run.
    pub fn accepts(&self, ticket: Ticket, now: Duration) -> bool {
        !self.blocked
            && ticket == self.current
            && matches!(self.phase, Phase::Running(end) if now < end)
    }

    /// An unchanged counter or heartbeat must never extend the deadline.
    pub fn progress(&mut self, ticket: Ticket, now: Duration, units: u64) -> bool {
        if !self.accepts(ticket, now) || units <= self.completed_units {
            return false;
        }
        self.completed_units = units;
        self.phase = Phase::Running(now.saturating_add(ticket.0.limit()));
        true
    }

    /// Trusted local throttling or idle wait, distinct from a user pause.
    /// Preserve the remaining budget even across repeated pauses.
    pub fn waiting(&mut self, ticket: Ticket, now: Duration, waiting: bool) {
        if self.blocked || ticket != self.current {
            return;
        }
        match (self.phase, waiting) {
            (Phase::Running(end), true) if now < end => self.phase = Phase::Suspended(end - now),
            (Phase::Suspended(left), false) => {
                self.phase = Phase::Running(now.saturating_add(left))
            }
            _ => (),
        }
    }

    /// Drive from a process wait or a deadline, never from the UI thread.
    /// Each escalation is returned once and has its own grace period.
    pub fn poll(&mut self, ticket: Ticket, now: Duration) -> Step {
        if ticket != self.current {
            return Step::Park;
        }
        if let Phase::Running(end) = self.phase
            && now >= end
        {
            self.timed_out_at = Some(end);
        }
        match self.phase {
            Phase::Running(_) | Phase::Suspended(_) | Phase::Cancelling(_) if self.blocked => (),
            Phase::Running(end) | Phase::Cancelling(end) | Phase::Stopping(end) if now < end => {
                return Step::Wait(end - now);
            }
            Phase::Running(_) if ticket.0 == Role::Scanner => {
                self.phase = Phase::Cancelling(now.saturating_add(GRACE));
                return Step::Cancel;
            }
            Phase::Running(_) | Phase::Cancelling(_) => (),
            Phase::Stopping(_) => {
                self.phase = Phase::AwaitExit;
                return Step::CloseJob;
            }
            _ => return Step::Park,
        }
        self.phase = Phase::Stopping(now.saturating_add(GRACE));
        Step::Stop
    }

    /// Only call after observing the original process handle signalled.
    /// A clean exit after a timeout still counts as a failure. One scanner
    /// in this lab serves one volume, so that volume requires manual retry.
    pub fn exited(&mut self, ticket: Ticket, now: Duration, success: bool) -> bool {
        if ticket != self.current
            || matches!(self.phase, Phase::Ready | Phase::Retry(_) | Phase::Manual)
        {
            return false;
        }
        if success && self.accepts(ticket, now) {
            self.phase = Phase::Ready;
        } else {
            let timeout = match self.phase {
                Phase::Running(end) if now >= end => Some(end),
                _ => self.timed_out_at,
            };
            let fault = timeout.unwrap_or(now);
            let recent = self
                .last_fault
                .replace(fault)
                .is_some_and(|last| fault.saturating_sub(last) <= WINDOW);
            let scan_timeout = ticket.0 == Role::Scanner && timeout.is_some();
            self.phase = if recent || scan_timeout || self.automatic_retries >= 2 {
                Phase::Manual
            } else {
                Phase::Retry(now.saturating_add(BACKOFF))
            };
        }
        true
    }
}

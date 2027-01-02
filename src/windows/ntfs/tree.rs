//! Bounded NTFS experiment, isolated from the Explorer process and the demo.
use super::{watch::Watch, *};
use folder_meter::{
    Language, Size,
    binding::NAMES,
    format_bytes,
    scan::{self, Cache, Reading, Schedule, Step},
    snapshot::{Builder, Outcome},
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
};

static UNINTERRUPTED: AtomicBool = AtomicBool::new(false);
// A cutoff for useful work, never a request to wait this long.
const DISCOVERY_BUDGET: Duration = Duration::from_millis(500);

fn check_cancelled(stop: &AtomicBool) -> Check<()> {
    if stop.load(Ordering::Acquire) {
        Err("scan cancelled")
    } else {
        Ok(())
    }
}
fn check_budget(stop: &AtomicBool, started: Instant) -> Check<()> {
    check_cancelled(stop)?;
    if started.elapsed() >= Duration::from_secs(12) {
        return Err("lab deadline");
    }
    Ok(())
}
#[cfg(test)]
thread_local! { static PAGE_ALLOCS: std::cell::Cell<u32> = const {std::cell::Cell::new(0)}; }

#[cfg(test)]
thread_local! { static AFTER_OPEN: std::cell::Cell<Option<fn()>> = const { std::cell::Cell::new(None) }; }

struct Frame {
    handle: Owned,
    entry: Entry,
    page: Box<Page>,
    offset: usize,
    first: bool,
    node: usize,
}
impl Frame {
    fn new(handle: Owned, entry: Entry, node: usize, spare: Option<Box<Page>>) -> Self {
        Self {
            handle,
            entry,
            page: spare.unwrap_or_else(|| {
                #[cfg(test)]
                PAGE_ALLOCS.set(PAGE_ALLOCS.get() + 1);
                Box::new(Page([0; 16384]))
            }),
            offset: 16384,
            first: true,
            node,
        }
    }
    fn validate(&self, volume: u64) -> Check<()> {
        validate_directory(&self.handle, self.entry, volume)
    }
    fn refill(&mut self, root: bool) -> Check<bool> {
        let class = if self.first {
            FileIdExtdDirectoryRestartInfo
        } else {
            FileIdExtdDirectoryInfo
        };
        // Start a branch with a short, aligned suffix. The parser always
        // drains to the end of the page, even when NTFS returns fewer names.
        // Continue on the same handle with the full page, without restarting.
        let compact = root && self.first;
        #[cfg(test)]
        let compact = compact && !flat::FULL_PAGE.get();
        let offset = if compact {
            self.page.0.len() - records::FIRST_PAGE_BYTES
        } else {
            0
        };
        let buffer = &mut self.page.0[offset..];
        buffer.fill(0);
        #[cfg(test)]
        let started = (root && self.first && flat::MEASURE.get()).then(Instant::now);
        #[cfg(test)]
        let page_start = profile::stamp();
        // SAFETY: this cursor owns the only enumerator on a synchronous handle.
        let result = unsafe {
            GetFileInformationByHandleEx(
                self.handle.0,
                class,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
            )
        };
        #[cfg(test)]
        profile::page(page_start);
        #[cfg(test)]
        if let Some(started) = started {
            flat::PAGE_TIME.set(Some((buffer.len(), started.elapsed(), self.node)));
            flat::MEASURE.set(false);
        }
        match result {
            Ok(()) => {
                self.first = false;
                self.offset = offset;
                Ok(true)
            }
            Err(e) if e.code() == ERROR_NO_MORE_FILES.to_hresult() => Ok(false),
            Err(e) if e.code() == E_ACCESSDENIED => Err(DENIED),
            Err(_) => Err("incomplete directory listing"),
        }
    }
}

fn observe(h: &Owned, mut entry: Entry, volume: u64, directory: bool) -> Check<Entry> {
    let id = identify(h, directory)?;
    let basic = info!(h, FileBasicInfo, FILE_BASIC_INFO);
    if id.VolumeSerialNumber != volume || id.FileId.Identifier != entry.id {
        return Err("unexpected file identity");
    }
    if basic.FileAttributes != entry.attrs {
        return Err("unexpected attributes");
    }
    #[cfg(test)]
    if directory && entry.change != basic.ChangeTime {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| eprintln!("LAB_DIRECTORY parent time differs from handle"));
    }
    // Preserve the live stamp. The single-name file path below also
    // compares the original listing with both handle observations.
    entry.change = basic.ChangeTime;
    Ok(entry)
}
fn file_allocation(
    h: &Owned,
    listed: Entry,
    entry: Entry,
    stat: FILE_STANDARD_INFO,
    check: impl FnOnce() -> Check<()>,
) -> Check<(u64, bool)> {
    if stat.Directory != 0
        || stat.DeletePending != 0
        || stat.NumberOfLinks == 0
        || stat.EndOfFile < 0
        || stat.AllocationSize < 0
    {
        return Err("invalid file metadata");
    }
    let linked = stat.NumberOfLinks > 1;
    if linked {
        // NTFS can leave stale lengths and times in another name's
        // directory record. Use only the already verified handle.
        check()?;
        if info!(h, FileStandardInfo, FILE_STANDARD_INFO) != stat {
            return Err("file changed");
        }
    } else if !listed.matches_file(entry.change, stat.EndOfFile, stat.AllocationSize) {
        return Err("file changed");
    }
    let basic = info!(h, FileBasicInfo, FILE_BASIC_INFO);
    if basic.ChangeTime != entry.change || basic.FileAttributes != entry.attrs {
        return Err("file changed");
    }
    Ok((stat.AllocationSize as u64, linked))
}

fn validate_directory(h: &Owned, stamp: Entry, volume: u64) -> Check<()> {
    if observe(h, stamp, volume, true)?.change != stamp.change {
        return Err("directory changed during measurement");
    }
    Ok(())
}

// The membership check already reads the live ID, attributes and change
// time. Keep that stamp instead of reading all three classes twice.
fn verified_stamp(
    parent: &Owned,
    meta: &Owned,
    name: &str,
    vol: u64,
    entry: Entry,
) -> Check<Entry> {
    #[cfg(test)]
    if flat::EXTRA_READS.get() {
        let stamp = observe(meta, entry, vol, true)?;
        verify(parent, meta, name, true, vol, stamp)?;
        return Ok(stamp);
    }
    verify(parent, meta, name, true, vol, entry)
}

// Identify the three measurement roots before starting the watch. Opening
// these directory objects can itself make delayed NTFS index updates visible.
// No descendant is enumerated and no size is accepted during discovery.
pub(super) fn discover(
    parent: &Owned,
    slot: usize,
    vol: u64,
    expected: Option<[u8; 16]>,
    checkpoint: impl Fn() -> Check<()>,
) -> Check<(Entry, Owned)> {
    #[cfg(test)]
    let mut detail = flat::detail(slot);
    let name = NAMES[slot];
    let entry = lookup(parent, name, true)?;
    #[cfg(test)]
    detail("lookup");
    if expected.is_some_and(|id| id != entry.id) {
        return Err("measurement root changed");
    }
    let mut buf = [0; 256];
    let wide = wide_name(name, &mut buf)?;
    checkpoint()?;
    let meta = native_open(Request::Metadata {
        parent: Some(parent),
        name: wide,
        directory: true,
    })?;
    #[cfg(test)]
    detail("open_metadata");
    #[cfg(test)]
    if let Some(pause) = AFTER_OPEN.take() {
        pause();
    }
    // A synchronous open may return long after Esc or the deadline.
    // Drop its handle without starting a fresh metadata query in that case.
    checkpoint()?;
    let stamp = verified_stamp(parent, &meta, name, vol, entry)?;
    #[cfg(test)]
    detail("verify");
    Ok((stamp, meta))
}

// Reopen independently by name under observation. Closing the initial
// handles before arming the watch lets NTFS publish delayed index changes.
fn confirm_roots(
    parent: &Owned,
    vol: u64,
    anchors: &[Entry; 3],
    checkpoint: impl Fn() -> Check<()>,
) -> Check<[Owned; 3]> {
    let confirm = |i: usize| {
        checkpoint()?;
        let expected = anchors[i];
        let (actual, meta) = discover(parent, i, vol, Some(expected.id), &checkpoint)?;
        if actual.id != expected.id
            || actual.attrs != expected.attrs
            || actual.change != expected.change
        {
            return Err("measurement root changed");
        }
        Ok(meta)
    };
    let verified = [confirm(0)?, confirm(1)?, confirm(2)?];
    checkpoint()?;
    Ok(verified)
}

struct Branch {
    stack: Vec<Frame>,
    // Only the buffer is reused, never the handle, name or cursor.
    // Having a spare implies the stack is below its depth limit.
    spare: Option<Box<Page>>,
    visited: u32,
}
impl Branch {
    fn start(parent: &Owned, slot: usize, vol: u64, entry: Entry) -> Check<Self> {
        let name = NAMES[slot];
        let mut buf = [0; 256];
        let wide = wide_name(name, &mut buf)?;
        let meta = native_open(Request::Metadata {
            parent: Some(parent),
            name: wide,
            directory: true,
        })?;
        Self::from_metadata(parent, slot, vol, entry, &meta)
    }

    fn from_metadata(
        parent: &Owned,
        slot: usize,
        vol: u64,
        entry: Entry,
        meta: &Owned,
    ) -> Check<Self> {
        #[cfg(test)]
        let mut detail = flat::detail(slot);
        validate_directory(meta, entry, vol)?;
        #[cfg(test)]
        detail("validate");
        let h = for_listing(meta)?;
        #[cfg(test)]
        detail("listing");
        verify(parent, &h, NAMES[slot], true, vol, entry)?;
        #[cfg(test)]
        detail("verify_listing");
        Ok(Self {
            stack: vec![Frame::new(h, entry, slot + 1, None)],
            spare: None,
            visited: 0,
        })
    }

    fn revalidate(&self, s: &Session<'_>) -> Check<()> {
        // Use the live change event as an interruptible wait. The meter
        // releases its lock first. Always revalidate identities after waiting.
        let delay = super::load::delay()?;
        if !delay.is_zero() {
            // A costly page may need more than one 25 ms cancellation slice.
            // Count time actually spent waiting, including late wakeups.
            let started = Instant::now();
            let mut left = delay;
            while left >= Duration::from_millis(1) {
                check_cancelled(s.stop)?;
                s.watch.wait(left.as_millis().min(25) as u32)?;
                left = delay.saturating_sub(started.elapsed());
            }
            #[cfg(test)]
            profile::pause(delay, started.elapsed());
        }
        s.boundary()?;
        for ancestor in &self.stack {
            ancestor.validate(s.volume)?;
        }
        Ok(())
    }

    fn advance(
        &mut self,
        s: &Session<'_>,
        outline: Option<&mut Builder>,
        discovery: bool,
        initial: Option<Schedule>,
    ) -> Check<Step> {
        let mut name_buf = [0u16; 255];
        loop {
            let Some(frame) = self.stack.last() else {
                return Ok(Step::End);
            };
            let refill = frame.offset == frame.page.0.len();
            // The scheduler already checked the watch on entry. Parsing a
            // buffered record is local. Check again before any child open.
            // Discovery does not use the scheduler and keeps its own check.
            let check = discovery || refill;
            #[cfg(test)]
            let check = check || siblings::LEGACY.get();
            if check {
                s.check()?;
            }
            if refill {
                let peek = matches!(initial, Some(Schedule::ThreeWay | Schedule::Refresh(_)))
                    && frame.first
                    && self.stack.len() == 1;
                #[cfg(test)]
                let peek = peek && !siblings::LEGACY.get();
                // Keep lookup() off the active cursor. Rewinding an ancestor's
                // enumerator here would count entries twice.
                let root = self.stack.len() == 1;
                self.revalidate(s)?;
                let frame = self.stack.last_mut().ok_or("lost cursor")?;
                if !frame.refill(root)? {
                    frame.validate(s.volume)?;
                    #[cfg(test)]
                    let mut close = (root && frame.node == 1).then(|| flat::detail(0));
                    self.spare = self.stack.pop().map(|old| old.page);
                    #[cfg(test)]
                    if let Some(record) = &mut close {
                        record("close_listing");
                    }
                    continue;
                }
                if peek
                    && records::defer_first_page(
                        &frame.page.0[frame.offset..],
                        matches!(initial, Some(Schedule::ThreeWay)),
                    )
                    .map_err(|_| "invalid directory record")?
                {
                    return Ok(Step::Defer);
                }
            }
            let frame = self.stack.last_mut().ok_or("lost page")?;
            let mut rest = &frame.page.0[frame.offset..];
            let (entry, name) =
                records::next(&mut rest, &mut name_buf).map_err(|_| "invalid directory record")?;
            frame.offset = frame.page.0.len() - rest.len();
            if matches!(name, [46] | [46, 46]) {
                continue;
            }
            if !records::component(name) {
                return Err("invalid component");
            }
            if self.visited >= scan::MAX_ENTRIES {
                return Ok(Step::Limit);
            }
            self.visited += 1;
            let directory = entry.attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
            if entry.allocated < 0 || entry.logical < 0 || entry.id == [0; 16] {
                return Err("invalid metadata");
            }
            // After a disrupted attempt, touch only directories and names
            // of the one file whose metadata may have triggered a signal.
            if (discovery && !directory && s.alias_hint.get() != Some(entry.id))
                || !entry.allowed(directory)
            {
                return Ok(Step::Skip);
            }
            if directory {
                if self.stack.len() >= scan::MAX_DEPTH {
                    return Ok(Step::Limit);
                }
                if entry.id == s.lab.id
                    || entry.id == s.root_id
                    || self.stack.iter().any(|a| a.entry.id == entry.id)
                {
                    return Err("directory cycle");
                }
            }
            s.check()?;
            let current = self.stack.last().ok_or("missing parent")?;
            let parent = &current.handle;
            #[cfg(test)]
            let opening = profile::stamp();
            let h = match native_open(Request::Metadata {
                parent: Some(parent),
                name,
                directory,
            }) {
                Err(DENIED) => return Ok(Step::ChildDenied),
                other => other?,
            };
            #[cfg(test)]
            let opened = opening.map(|start| (start, Instant::now()));
            let listed = entry;
            let entry = observe(&h, listed, s.volume, directory)?;
            if !directory && !discovery {
                // A notification can arrive before NumberOfLinks is known.
                s.alias_hint.set(Some(entry.id));
            }
            s.check()?;
            if directory {
                let listing = match for_listing(&h) {
                    Err(DENIED) => return Ok(Step::ChildDenied),
                    other => other?,
                };
                let node = match outline {
                    Some(b) => b.enter(current.node, name)?,
                    None => 0,
                };
                self.stack
                    .push(Frame::new(listing, entry, node, self.spare.take()));
                return Ok(Step::Enter);
            }
            if discovery {
                // NTFS may update a stale name on open/close. Never publish
                // measurements or construct a snapshot under the retry watch.
                return Ok(Step::Skip);
            }
            let stat = info!(h, FileStandardInfo, FILE_STANDARD_INFO);
            if stat.NumberOfLinks == 1 {
                s.alias_hint.set(None);
            }
            let (bytes, linked) = file_allocation(&h, listed, entry, stat, || s.check())?;
            if let Some(b) = outline {
                if linked {
                    b.add_hard_link(current.node, bytes)?;
                } else {
                    b.add_file(current.node, bytes)?;
                }
            }
            #[cfg(test)]
            if let Some((start, opened)) = opened {
                let verified = Instant::now();
                drop(h);
                profile::file(start, opened, verified, Instant::now());
            }
            return Ok(if linked {
                Step::HardLink(bytes)
            } else {
                Step::Bytes(bytes)
            });
        }
    }
}

/// Pin the verified objects across cold retries. Timestamps may advance
/// after ordinary writes. A new object at any of the same names is rejected.
struct Identity {
    volume: u64,
    root: [u8; 16],
    lab: [u8; 16],
    branches: [[u8; 16]; 3],
}

/// A session cannot outlive its one-shot watch. No cached paths or open files.
struct Session<'a> {
    stop: &'a AtomicBool,
    root: &'a Owned,
    volume: u64,
    root_id: [u8; 16],
    lab: Entry,
    anchors: [Entry; 3],
    // Per attempt, including retries. No timings or hints in the cache.
    first_turns: Schedule,
    // Attribute handles opened under observation, consumed once.
    // They never enter the size cache or the next scan attempt.
    confirmed: [Option<Owned>; 3],
    folder: Owned,
    watch: Watch,
    started: Instant,
    target: Option<Volume>,
    cache: Option<Cache<3>>,
    entered_directory: bool,
    // Only a filter during the bounded preparation of a fresh attempt.
    // Always perform the regular relative open and identity checks.
    alias_hint: std::cell::Cell<Option<[u8; 16]>>,
}
impl<'a> Session<'a> {
    #[cfg(test)]
    fn start(root: &'a Owned, target: Option<Volume>, stop: &'a AtomicBool) -> Check<Self> {
        Self::start_matching(root, target, stop, Instant::now(), None)
    }
    fn identity(&self) -> Identity {
        Identity {
            volume: self.volume,
            root: self.root_id,
            lab: self.lab.id,
            branches: self.anchors.map(|e| e.id),
        }
    }
    fn start_matching(
        root: &'a Owned,
        target: Option<Volume>,
        stop: &'a AtomicBool,
        started: Instant,
        pinned: Option<&Identity>,
    ) -> Check<Self> {
        #[cfg(test)]
        flat::mark("session");
        let checkpoint = || check_budget(stop, started);
        checkpoint()?;
        if let Some(expected) = target {
            volume::verify(expected)?;
        }
        #[cfg(test)]
        flat::mark("volume");
        checkpoint()?;
        let id = identify(root, true)?;
        let volume = id.VolumeSerialNumber;
        if pinned.is_some_and(|p| p.volume != volume || p.root != id.FileId.Identifier) {
            return Err("drive changed");
        }
        checkpoint()?;
        let lab = lookup(root, LAB, true)?;
        if pinned.is_some_and(|p| p.lab != lab.id) {
            return Err("lab replaced");
        }
        checkpoint()?;
        let meta = open(Some(root), LAB, true)?;
        checkpoint()?;
        let lab = verified_stamp(root, &meta, LAB, volume, lab)?;
        checkpoint()?;
        let folder = for_listing(&meta)?;
        #[cfg(test)]
        flat::mark("lab");
        let mut costs = [(Duration::ZERO, Duration::ZERO); 3];
        let mut anchor = |slot| {
            checkpoint()?;
            let start = Instant::now();
            let (entry, handle) = discover(
                &folder,
                slot,
                volume,
                pinned.map(|p| p.branches[slot]),
                checkpoint,
            )?;
            #[cfg(test)]
            let mut detail = flat::detail(slot);
            let closing = Instant::now();
            drop(handle);
            costs[slot] = (closing.duration_since(start), closing.elapsed());
            #[cfg(test)]
            detail("close_before_watch");
            Ok(entry)
        };
        let anchors = [anchor(0)?, anchor(1)?, anchor(2)?];
        #[cfg(test)]
        flat::mark("anchors");
        checkpoint()?;
        let watch = Watch::start(&meta)?;
        #[cfg(test)]
        flat::mark("watch");
        let confirmed = confirm_roots(&folder, volume, &anchors, || {
            checkpoint()?;
            watch.check()
        })?
        .map(Some);
        #[cfg(test)]
        flat::mark("confirm");
        let s = Self {
            stop,
            root,
            volume,
            root_id: id.FileId.Identifier,
            lab,
            anchors,
            first_turns: Schedule::after_discovery(costs),
            confirmed,
            folder,
            watch,
            started,
            target,
            cache: Some(Cache::default()),
            entered_directory: false,
            alias_hint: std::cell::Cell::new(None),
        };
        s.boundary()?;
        #[cfg(test)]
        flat::mark("roots");
        Ok(s)
    }
    fn check(&self) -> Check<()> {
        #[cfg(test)]
        siblings::CHECKS.set(siblings::CHECKS.get() + 1);
        check_budget(self.stop, self.started)?;
        self.watch.check()
    }
    // Check once per directory page and before delivery, not for each file.
    fn boundary(&self) -> Check<()> {
        check_budget(self.stop, self.started)?;
        if let Some(expected) = self.target {
            volume::verify(expected)?;
        }
        self.check()?;
        let current = verify(self.root, &self.folder, LAB, true, self.volume, self.lab)?;
        if current.change != self.lab.change {
            return Err("directory changed during measurement");
        }
        self.check()
    }
    // Keep the watch through aggregation. Nothing prepared by the caller
    // escapes if the last validation or the I/O completion fails.
    fn finish<T>(self, prepared: T) -> Check<T> {
        self.boundary()?;
        self.watch.finish()?;
        check_budget(self.stop, self.started)?;
        Ok(prepared)
    }
    #[cfg(test)]
    fn read(&mut self, ready: impl FnMut(usize, Reading)) -> Check<([Reading; 3], bool)> {
        self.read_into(Schedule::default(), ready, None, &mut |_| {})
    }
    // Final validation and cache hits both require fresh handles. Release
    // all three before the caller's final check of the watch and parent.
    fn recheck_roots(&self) -> Check<()> {
        let handles = confirm_roots(&self.folder, self.volume, &self.anchors, || self.check())?;
        #[cfg(test)]
        let mut detail = flat::detail(0);
        drop(handles);
        #[cfg(test)]
        detail("close_batch");
        Ok(())
    }
    /// A renderer must never start a fresh traversal to replace a lost hit.
    /// Any failed validation consumes this session's cache permanently.
    fn cached(&mut self) -> Check<Option<[Reading; 3]>> {
        let mut cache = self.cache.take().ok_or("session revoked")?;
        self.boundary()?;
        let hit = cache.get(self.started.elapsed(), true);
        if hit.is_some() {
            #[cfg(test)]
            flat::mark("cache_lookup");
            self.recheck_roots()?;
            #[cfg(test)]
            flat::mark("cache_roots");
            self.boundary()?;
        }
        self.cache = Some(cache);
        Ok(hit)
    }
    // Consume a failed session. No rows, cache entries, paths, or handles
    // survive. Only a new, fully watched session can measure anything.
    fn prepare_retry(mut self, pause: Instant) -> Check<()> {
        check_budget(self.stop, self.started)?;
        self.cache = None;
        self.confirmed = Default::default();
        self.watch = Watch::for_discovery(&self.folder)?;
        self.boundary()?;
        self.recheck_roots()?;
        let mut remaining = 256;
        'roots: for (i, &entry) in self.anchors.iter().enumerate() {
            self.boundary()?;
            if remaining == 0 || pause.elapsed() >= DISCOVERY_BUDGET {
                break;
            }
            let mut branch = Branch::start(&self.folder, i, self.volume, entry)?;
            loop {
                if remaining == 0 || pause.elapsed() >= DISCOVERY_BUDGET {
                    break 'roots;
                }
                remaining -= 1;
                match branch.advance(&self, None, true, None)? {
                    Step::End => break,
                    Step::Enter | Step::Skip => {}
                    Step::ChildDenied | Step::Limit => break 'roots,
                    _ => return Err("unexpected discovery step"),
                }
            }
        }
        #[cfg(test)]
        println!(
            "LAB_REFRESH steps={} us={}",
            256 - remaining,
            pause.elapsed().as_micros()
        );
        self.boundary()
    }
    fn start_branch(&self, slot: usize, confirmed: Option<&Owned>) -> Check<Branch> {
        let entry = self.anchors[slot];
        let Some(meta) = confirmed else {
            return Branch::start(&self.folder, slot, self.volume, entry);
        };
        // A retained handle can outlive a rename. Check its current parent
        // before requesting LIST_DIRECTORY, then verify the listing itself.
        #[cfg(test)]
        let mut detail = flat::detail(slot);
        verify(&self.folder, meta, NAMES[slot], true, self.volume, entry)?;
        #[cfg(test)]
        detail("recheck_parent");
        self.check()?;
        Branch::from_metadata(&self.folder, slot, self.volume, entry, meta)
    }
    fn read_into(
        &mut self,
        schedule: Schedule,
        ready: impl FnMut(usize, Reading),
        mut outline: Option<&mut Builder>,
        progress: &mut dyn FnMut(u32),
    ) -> Check<([Reading; 3], bool)> {
        let mut confirmed = std::mem::take(&mut self.confirmed);
        if let Some(rows) = self.cached()? {
            return Ok((rows, true));
        }
        // An explicit F5 plan comes from an actual complete snapshot and
        // takes precedence over indirect timing evidence.
        let initial = schedule;
        let schedule = match initial {
            Schedule::ThreeWay => self.first_turns,
            explicit => explicit,
        };
        let mut cache = self.cache.take().ok_or("session revoked")?;
        let start = self.started.elapsed();
        let mut branches: [Option<Branch>; 3] = [None, None, None];
        let mut previous = None;
        let mut visited = 0u32;
        let mut entered = false;
        let mut unopened = 3;
        let rows = scan::run_with(
            schedule,
            || self.check(),
            |i| {
                #[cfg(test)]
                let opening = branches[i].is_none();
                let switched = previous.replace(i) != Some(i);
                if let Some(branch) = &branches[i] {
                    // A suspended cursor can still have unused entries on its
                    // page. Revalidate before consuming any of those names.
                    if switched
                        && branch
                            .stack
                            .last()
                            .is_some_and(|f| f.offset < f.page.0.len())
                    {
                        branch.revalidate(self)?;
                    }
                } else {
                    unopened -= 1;
                    #[cfg(test)]
                    if i == 1 {
                        flat::mark("before_small");
                    }
                    if let Some(expected) = self.target {
                        volume::verify(expected)?;
                    }
                    branches[i] = Some(match self.start_branch(i, confirmed[i].as_ref()) {
                        Err(DENIED) => {
                            drop(confirmed[i].take());
                            self.boundary()?;
                            return Ok(Step::RootDenied);
                        }
                        other => other?,
                    });
                    #[cfg(test)]
                    if i < 2 {
                        flat::mark(if i == 0 { "wide_open" } else { "small_open" });
                    }
                }
                let step = branches[i].as_mut().ok_or("branch")?.advance(
                    self,
                    outline.as_deref_mut(),
                    false,
                    (unopened > 0).then_some(initial),
                )?;
                entered |= matches!(step, Step::Enter);
                #[cfg(test)]
                if i == 0 && opening {
                    flat::mark("wide_first");
                }
                if matches!(step, Step::Defer) {
                    return Ok(step);
                }
                if matches!(step, Step::End | Step::Limit) {
                    // Closing a wide root can stall the worker. Do it when
                    // the cursor is finished, before handing out its result.
                    #[cfg(test)]
                    let mut detail = flat::detail(i);
                    drop(confirmed[i].take());
                    #[cfg(test)]
                    detail("close_metadata");
                    branches[i] = None;
                    self.boundary()?;
                } else {
                    visited += 1;
                    if visited.is_multiple_of(256) {
                        self.check()?;
                        progress(visited);
                    }
                }
                Ok(step)
            },
            ready,
        );
        self.entered_directory = entered;
        let rows = rows?;
        self.check()?;
        self.recheck_roots()?;
        self.boundary()?;
        cache.save(start, rows);
        self.cache = Some(cache);
        Ok((rows, false))
    }
}

// Timing comparisons and race tests that depend on a specific first slot
// use an explicit stable order, independent of host scheduling jitter.
#[cfg(test)]
const FIXED_ORDER: Schedule = Schedule::Refresh([true; 3]);

#[cfg(test)]
fn cold<'a>(
    root: &'a Owned,
    target: Option<Volume>,
    outline: Option<&mut Builder>,
    emit: impl FnMut(Option<(usize, Reading)>),
) -> Check<(Session<'a>, [Reading; 3])> {
    cold_with(
        root,
        target,
        &UNINTERRUPTED,
        Schedule::default(),
        outline,
        &mut |_| {},
        emit,
    )
}

#[cfg(test)]
fn cold_with<'a>(
    root: &'a Owned,
    target: Option<Volume>,
    stop: &'a AtomicBool,
    schedule: Schedule,
    outline: Option<&mut Builder>,
    progress: &mut dyn FnMut(u32),
    emit: impl FnMut(Option<(usize, Reading)>),
) -> Check<(Session<'a>, [Reading; 3])> {
    scan_session(
        Session::start(root, target, stop)?,
        schedule,
        outline,
        progress,
        emit,
    )
}

// Retry only a reported change during a cold calculation. Do not retry
// loss of observation, identity mismatch, access errors or cache validation.
fn scan_session<'a>(
    mut session: Session<'a>,
    schedule: Schedule,
    mut outline: Option<&mut Builder>,
    progress: &mut dyn FnMut(u32),
    mut emit: impl FnMut(Option<(usize, Reading)>),
) -> Check<(Session<'a>, [Reading; 3])> {
    let (root, target, stop) = (session.root, session.target, session.stop);
    let start = session.started;
    let original = session.identity();
    // Freshly opened nested directories may produce consecutive NTFS
    // notifications. Three disrupted attempts stop the trial, regardless
    // of cause. The original session budget applies across all attempts.
    use folder_meter::progress::ATTEMPTS;
    for pass in 1..=ATTEMPTS {
        match session.read_into(
            schedule,
            |slot, row| emit(Some((slot, row))),
            outline.as_deref_mut(),
            progress,
        ) {
            Ok((rows, false)) => return Ok((session, rows)),
            Ok((_, true)) => return Err("unexpected cache hit"),
            Err(super::watch::CHANGED) if pass == ATTEMPTS => return Err("frequent tree changes"),
            Err(super::watch::CHANGED) => {
                if let Some(b) = outline.as_deref_mut() {
                    *b = Builder::lab();
                }
                emit(None);
                let pause = Instant::now();
                if pass == 1 && (session.entered_directory || session.alias_hint.get().is_some()) {
                    session.prepare_retry(pause)?;
                } else {
                    drop(session);
                }
                while let Some(left) = Duration::from_millis(150).checked_sub(pause.elapsed()) {
                    check_budget(stop, start)?;
                    std::thread::sleep(left.min(Duration::from_millis(15)));
                }
                session = Session::start_matching(root, target, stop, start, Some(&original))?;
            }
            Err(reason) => return Err(reason),
        }
    }
    Err("unstable tree")
}

enum Output {
    Report(Builder),
    Text,
    CacheProbe,
}

impl Output {
    fn outline(&mut self) -> Option<&mut Builder> {
        match self {
            Self::Report(builder) => Some(builder),
            Self::Text | Self::CacheProbe => None,
        }
    }
}

pub fn measure(check_cache: bool) -> Check<()> {
    scan_lab(
        Schedule::default(),
        if check_cache {
            Output::CacheProbe
        } else {
            Output::Text
        },
        &mut |_| {},
        &UNINTERRUPTED,
        &mut |_| {},
    )
    .map(|_| ())
}
pub fn report(
    schedule: Schedule,
    emit: &mut dyn FnMut(folder_meter::progress::Change),
    stop: &AtomicBool,
    progress: &mut dyn FnMut(u32),
) -> Check<Outcome> {
    scan_lab(
        schedule,
        Output::Report(Builder::lab()),
        emit,
        stop,
        progress,
    )?
    .ok_or("missing report")
}
fn scan_lab(
    schedule: Schedule,
    mut output: Output,
    emit: &mut dyn FnMut(folder_meter::progress::Change),
    stop: &AtomicBool,
    progress: &mut dyn FnMut(u32),
) -> Check<Option<Outcome>> {
    // SAFETY: applies to this diagnostic worker only, which exits after the run.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) }
        .map_err(|_| "background priority")?;
    let started = Instant::now();
    check_cancelled(stop)?;
    let (target, root) = checked_lab_root(|| check_budget(stop, started))?;
    let console = !matches!(output, Output::Report(_));
    // Drive verification and all retries consume the same deadline.
    let session = Session::start_matching(&root, Some(target), stop, started, None)?;
    let (session, rows) = scan_session(session, schedule, output.outline(), progress, |event| {
        emit(event);
        if !console {
            return;
        }
        let Some((i, r)) = event else {
            println!(
                "Дерево изменилось. Предварительные числа отозваны. Повторный расчёт не раньше чем через 150 мс."
            );
            return;
        };
        let text = match r.size {
            Size::Complete(n) => format!("{} ({n} B)", format_bytes(n, Language::Ru)),
            Size::Partial(n) => format!(
                "частично, учтено {n} Б, пропусков {}, нет доступа {}",
                r.skipped, r.denied
            ),
            Size::Denied => "нет доступа".into(),
            _ => String::from("лимит"),
        };
        println!("+{:?}  {}  {text}", started.elapsed(), NAMES[i]);
        if r.hard_links != 0 {
            println!(
                "Имен файлов с жёсткими ссылками учтено отдельно — {}",
                r.hard_links
            );
        }
    })?;
    finish_scan(session, rows, output)
}

fn finish_scan(
    mut session: Session<'_>,
    rows: [Reading; 3],
    output: Output,
) -> Check<Option<Outcome>> {
    if let Output::Report(builder) = output {
        let report = builder.finish_report(rows)?;
        return session.finish(Some(report));
    }
    // read_into already re-opened every root by name. A second lookup is
    // diagnostic only. Never fall back to a scan on a missing cache entry.
    if rows.iter().any(|r| r.hard_links != 0) {
        println!(
            "Каждое имя учтено отдельно. Объём освобождаемого места может быть меньше. Кэш отключён."
        );
    }
    if matches!(output, Output::CacheProbe) && Cache::eligible(&rows) {
        let now = Instant::now();
        if session.cached()? != Some(rows) {
            return Err("cache mismatch");
        }
        println!(
            "Повтор с проверкой трёх папок без обхода потомков за {:?}",
            now.elapsed()
        );
    }
    session.finish(())?;
    println!("Снимок завершён. Дальнейшие изменения не отслеживаются.");
    Ok(None)
}

#[cfg(test)]
#[path = "flat.rs"]
mod flat;
#[cfg(test)]
#[path = "indicators.rs"]
mod indicators;
#[cfg(test)]
#[path = "large.rs"]
mod large;
#[cfg(test)]
#[path = "profile.rs"]
mod profile;
#[cfg(test)]
#[path = "resources.rs"]
mod resources;
#[cfg(test)]
#[path = "siblings.rs"]
mod siblings;

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::{self, OpenOptions},
        io::Write,
        os::windows::{fs::OpenOptionsExt, io::IntoRawHandle},
        path::{Path, PathBuf},
    };

    // Test-only writer. Production code has no access to this module. Only
    // remove files and empty directories this specific test created.
    pub(super) struct Fixture {
        root: PathBuf,
        files: Vec<PathBuf>,
        dirs: Vec<PathBuf>,
    }
    impl Fixture {
        pub(super) fn create(label: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("FolderMeter-{label}-{}", std::process::id()));
            fs::create_dir(&root).unwrap();
            let mut f = Self {
                root,
                files: vec![],
                dirs: vec![],
            };
            let lab = f.dir(&f.root.clone(), LAB);
            for name in NAMES {
                f.dir(&lab, name);
            }
            f
        }
        pub(super) fn dir(&mut self, parent: &Path, name: &str) -> PathBuf {
            let dir = parent.join(name);
            fs::create_dir(&dir).unwrap();
            self.dirs.push(dir.clone());
            dir
        }
        pub(super) fn write(&mut self, path: PathBuf, n: usize) -> u128 {
            let mut file = fs::File::create_new(&path).unwrap();
            self.files.push(path.clone());
            file.write_all(&vec![23; n]).unwrap();
            drop(file);
            Self::allocation(&path)
        }
        pub(super) fn allocation(path: &Path) -> u128 {
            let h = Owned(HANDLE(
                OpenOptions::new()
                    .access_mode(FILE_READ_ATTRIBUTES.0)
                    .open(path)
                    .unwrap()
                    .into_raw_handle(),
            ));
            let independent = || -> Check<u128> {
                let stat = info!(h, FileStandardInfo, FILE_STANDARD_INFO);
                u128::try_from(stat.AllocationSize).map_err(|_| "allocation")
            };
            independent().unwrap()
        }
        pub(super) fn handle(&self) -> Owned {
            // Let setup finish before sampling the stable fixture. This is
            // outside the measured interval and never hides a scan event.
            std::thread::sleep(Duration::from_millis(150));
            let file = OpenOptions::new()
                .access_mode((FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE).0)
                .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
                .custom_flags(
                    (FILE_FLAG_BACKUP_SEMANTICS
                        | FILE_FLAG_OPEN_REPARSE_POINT
                        | FILE_FLAG_OPEN_NO_RECALL)
                        .0,
                )
                .open(&self.root)
                .unwrap();
            Owned(HANDLE(file.into_raw_handle()))
        }
        pub(super) fn branch(&self, i: usize) -> PathBuf {
            self.root.join(LAB).join(NAMES[i])
        }
        pub(super) fn close_and_check(self) {
            let root = self.root.clone();
            drop(self);
            assert!(!root.try_exists().unwrap(), "fixture cleanup failed");
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            for file in &self.files {
                let _ = fs::remove_file(file);
            }
            for dir in self.dirs.iter().rev() {
                let _ = fs::remove_dir(dir);
            }
            let _ = fs::remove_dir(&self.root);
        }
    }

    // All paths below are freshly created for the current test, including
    // "Outside", which is outside the three scan roots but inside the fixture.
    fn system_tool(name: &str) -> std::process::Command {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};
        use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
        let mut buf = [0u16; 512];
        // SAFETY: bounded UTF-16 output, never use PATH or COMSPEC.
        let len = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
        assert!((1..buf.len()).contains(&len));
        let folder = PathBuf::from(OsString::from_wide(&buf[..len]));
        std::process::Command::new(folder.join(name))
    }
    fn junction(f: &mut Fixture, replace_root: bool) {
        // Literal relative arguments only. No path from the environment,
        // filesystem or the scanner is interpolated into a command line.
        let link = if replace_root {
            r"FolderMeterLab\FM-Codex"
        } else {
            r"FolderMeterLab\FM-Codex\redirect"
        };
        let status = system_tool("cmd.exe")
            .current_dir(&f.root)
            .args(["/d", "/c", "mklink", "/J", link, "Outside"])
            .output()
            .unwrap();
        assert!(status.status.success(), "junction fixture setup failed");
        let path = f.root.join(link);
        if !replace_root {
            f.dirs.push(path.clone());
        }
        assert_eq!(
            fs::canonicalize(&path).unwrap(),
            fs::canonicalize(f.root.join("Outside")).unwrap()
        );
    }

    fn not_sync_root() -> windows::core::Result<()> {
        Err(ERROR_NOT_A_CLOUD_SYNC_ROOT.to_hresult().into())
    }

    #[test]
    fn native_cloud_diagnostic_stops_before_listing_or_next_query() {
        use cloud::Outcome::*;
        let mut f = Fixture::create("cloudchecks");
        f.write(f.branch(0).join("item-private.bin"), 4096);
        let root = f.handle();
        let [a, b, c] = NAMES;
        let names = [LAB, a, LAB, b, LAB, c, LAB, a, b, c, LAB];
        let hr = ERROR_INVALID_FUNCTION.to_hresult();
        for (index, name) in names.into_iter().enumerate() {
            for unknown in [false, true] {
                let mut count = 0;
                LISTING_OPENS.set(0);
                PINNED_OPENS.set([0, 0]);
                let result = cloud::probe(&root, None, true, |_| {
                    count += 1;
                    if count <= index {
                        not_sync_root()
                    } else if unknown {
                        Err(hr.into())
                    } else {
                        Ok(())
                    }
                });
                let expected = if unknown {
                    Unknown(name, hr.0)
                } else {
                    SyncRoot(name)
                };
                assert_eq!(result, Ok(expected));
                assert_eq!(count, index + 1);
                assert_eq!(LISTING_OPENS.get(), u32::from(index > 0));
                assert_eq!(PINNED_OPENS.get(), [1, u32::from(index > 0)]);
            }
        }
        for branches in [false, true] {
            LISTING_OPENS.set(0);
            ITEM_OPENS.set(0);
            let mut count = 0;
            let result = cloud::probe(&root, None, branches, |_| {
                count += 1;
                not_sync_root()
            });
            assert_eq!(result, Ok(NoRoot));
            assert_eq!(count, if branches { names.len() } else { 2 });
            assert_eq!(LISTING_OPENS.get(), u32::from(branches));
            assert_eq!(ITEM_OPENS.get(), 0);
        }
        println!("LAB_CLOUD simulated_stops=22 child_listings=0 file_opens=0");
    }

    #[test]
    fn native_cloud_diagnostic_rechecks_same_handles_and_root_only() {
        use cloud::Outcome::*;
        let f = Fixture::create("cloudrepeat");
        let root = f.handle();
        for unknown in [false, true] {
            LISTING_OPENS.set(0);
            let mut first = None;
            let hr = ERROR_ACCESS_DENIED.to_hresult();
            let result = cloud::probe(&root, None, false, |h| {
                if let Some(handle) = first {
                    assert_eq!(h.0, handle);
                    if unknown { Err(hr.into()) } else { Ok(()) }
                } else {
                    first = Some(h.0);
                    not_sync_root()
                }
            });
            assert_eq!(
                result,
                Ok(if unknown {
                    Unknown(LAB, hr.0)
                } else {
                    SyncRoot(LAB)
                })
            );
            assert_eq!(LISTING_OPENS.get(), 0);
        }
        let mut handles = Vec::new();
        let result = cloud::probe(&root, None, true, |h| {
            handles.push(h.0);
            not_sync_root()
        });
        assert_eq!(result, Ok(NoRoot));
        let [lab, a, _, b, _, c, ..] = handles[..] else {
            panic!("missing query")
        };
        assert_eq!(handles, [lab, a, lab, b, lab, c, lab, a, b, c, lab]);
        let unique = [lab, a, b, c];
        for (i, h) in unique.iter().enumerate() {
            assert!(!unique[..i].contains(h));
        }
        println!("LAB_CLOUD rechecked_handles=4 root_only_stops=2");
    }

    #[test]
    fn native_cloud_diagnostic_rechecks_previous_branch() {
        let f = Fixture::create("cloudrename");
        let root = f.handle();
        let original = f.branch(0);
        let moved = f.root.join("moved");
        let mut calls = 0;
        let result = cloud::probe(&root, None, true, |_| {
            calls += 1;
            if calls == 11 {
                fs::rename(&original, &moved).unwrap();
                fs::create_dir(&original).unwrap();
            }
            not_sync_root()
        });
        assert_eq!(calls, 11);
        fs::remove_dir(&original).unwrap();
        fs::rename(&moved, &original).unwrap();
        assert_eq!(result, Err("directory membership changed"));
        println!("LAB_CLOUD replaced_previous=rejected");
    }

    #[test]
    fn native_cloud_diagnostic_skips_junction_before_open() {
        let mut f = Fixture::create("cloudjunction");
        f.dir(&f.root.clone(), "Outside");
        fs::remove_dir(f.branch(0)).unwrap();
        junction(&mut f, true);
        let root = f.handle();
        let mut calls = 0;
        PINNED_OPENS.set([0, 0]);
        let result = cloud::probe(&root, None, true, |_| {
            calls += 1;
            not_sync_root()
        });
        assert_eq!(result, Err("excluded before open"));
        assert_eq!(calls, 1);
        assert_eq!(PINNED_OPENS.get(), [1, 0]);
        println!("LAB_CLOUD junction_opens=0");
    }

    #[test]
    fn native_junction_is_skipped_before_open_and_never_cached() {
        let mut f = Fixture::create("junction");
        let outside = f.dir(&f.root.clone(), "Outside");
        f.write(outside.join("not-in-scope.bin"), 32768);
        let expected = f.write(f.branch(1).join("ok.bin"), 8192);
        junction(&mut f, false);
        let root = f.handle();
        EXCLUDED_OPENS.set(0);
        let (mut session, rows) = cold(&root, None, None, |_| {}).unwrap();
        assert_eq!(
            rows.map(|r| r.size),
            [
                Size::Partial(0),
                Size::Complete(expected),
                Size::Complete(0)
            ]
        );
        assert_eq!((rows[0].visited, rows[0].skipped), (1, 1));
        let (again, hit) = session.read(|_, _| {}).unwrap();
        assert!(!hit);
        assert_eq!(again, rows);
        assert_eq!(EXCLUDED_OPENS.get(), 0);
        println!("LAB_FS junction attempts_to_open_link=0 cached={hit}");
    }

    #[test]
    fn native_offline_file_is_skipped_before_open() {
        use std::os::windows::fs::MetadataExt;
        let mut f = Fixture::create("offline");
        // Brand new, empty, local test file. No real provider or placeholder.
        let path = f.branch(0).join("redirect");
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .attributes(FILE_ATTRIBUTE_OFFLINE.0)
            .open(&path)
            .unwrap();
        f.files.push(path);
        assert_ne!(
            file.metadata().unwrap().file_attributes() & FILE_ATTRIBUTE_OFFLINE.0,
            0
        );
        drop(file);
        let root = f.handle();
        EXCLUDED_OPENS.set(0);
        let (mut session, rows) = cold(&root, None, None, |_| {}).unwrap();
        assert_eq!(rows[0].size, Size::Partial(0));
        assert_eq!(rows[0].skipped, 1);
        assert!(!session.read(|_, _| {}).unwrap().1);
        assert_eq!(EXCLUDED_OPENS.get(), 0);
        println!("LAB_FS offline attempts_to_open_file=0 cached=false");
    }

    #[test]
    fn retry_rejects_same_name_replacement_before_native_open() {
        for (i, label) in ["pinlab", "pinbranch"].into_iter().enumerate() {
            let f = Fixture::create(label);
            let root = f.handle();
            PINNED_OPENS.set([0, 0]);
            let pin = Session::start(&root, None, &UNINTERRUPTED)
                .unwrap()
                .identity();
            assert!(PINNED_OPENS.get()[i] > 0);
            let path = if i == 0 {
                f.root.join(LAB)
            } else {
                f.branch(0)
            };
            let saved = f.root.join("saved");
            fs::rename(&path, &saved).unwrap();
            fs::create_dir(&path).unwrap();
            PINNED_OPENS.set([0, 0]);
            let reason =
                Session::start_matching(&root, None, &UNINTERRUPTED, Instant::now(), Some(&pin))
                    .err();
            let counts = PINNED_OPENS.get();
            fs::remove_dir(&path).unwrap();
            fs::rename(&saved, &path).unwrap();
            assert_eq!(
                reason,
                Some(if i == 0 {
                    "lab replaced"
                } else {
                    "measurement root changed"
                })
            );
            assert_eq!(counts[i], 0);
        }
        println!("LAB_IDENTITY replacements=2 replacement_opens=0");
    }

    #[test]
    fn cold_rename_stops_after_first_preview_without_retry() {
        let f = Fixture::create("coldrename");
        let root = f.handle();
        let path = f.branch(0);
        let saved = path.with_file_name("previous");
        let mut order = Vec::new();
        let reason = cold_with(
            &root,
            None,
            &UNINTERRUPTED,
            FIXED_ORDER,
            None,
            &mut |_| {},
            |event| {
                order.push(event.map(|x| x.0));
                if order.len() == 1 {
                    fs::rename(&path, &saved).unwrap();
                    fs::create_dir(&path).unwrap();
                }
            },
        )
        .err();
        fs::remove_dir(&path).unwrap();
        fs::rename(&saved, &path).unwrap();
        assert_eq!(reason, Some(super::super::watch::MEMBERSHIP));
        assert_eq!(order, [Some(0)]);
        println!("LAB_IDENTITY cold_rename=true previews=1 retries=0");
    }

    #[test]
    fn native_directory_replaced_after_identification_rejects_old_and_new_scan() {
        let mut f = Fixture::create("substitution");
        let outside = f.dir(&f.root.clone(), "Outside");
        f.write(outside.join("not-in-scope.bin"), 32768);
        let root = f.handle();
        let (mut session, _) = cold(&root, None, None, |_| {}).unwrap();
        let first = f.branch(0);
        let moved = f.root.join("saved");
        fs::rename(&first, &moved).unwrap();
        f.dirs.push(moved);
        junction(&mut f, true);
        // Force the stale directory record through the actual guarded open
        // independently of the watch. The replacement cannot get a cursor.
        assert!(Branch::start(&session.folder, 0, session.volume, session.anchors[0]).is_err());
        assert!(
            session
                .read(|_, _| panic!("reused previous result"))
                .is_err()
        );
        assert!(Session::start(&root, None, &UNINTERRUPTED).is_err());
        println!("LAB_FS substituted_root stale_cursor=false cache_rejected=true");
    }

    #[test]
    fn native_listing_with_attributes_only_is_denied_not_empty() {
        let f = Fixture::create("rights");
        let root = f.handle();
        let entry = lookup(&root, LAB, true).unwrap();
        let attributes = open(Some(&root), LAB, true).unwrap();
        let mut frame = Frame::new(attributes, entry, 0, None);
        assert_eq!(frame.refill(false), Err(DENIED));
        println!("LAB_FS attributes_only listing=denied");
    }

    #[test]
    fn native_acl_only_excludes_affected_branches() {
        let mut f = Fixture::create("denied");
        let a = f.branch(0);
        f.dir(&a, "restricted");
        let bytes = f.write(a.join("visible.txt"), 8192);
        // Only on freshly-created empty test directories. Deny LIST_DIRECTORY
        // without inheritance. Leave metadata, deletion and parent ACLs alone.
        for path in [
            r"FolderMeterLab\FM-Codex\restricted",
            r"FolderMeterLab\FM-Dis",
        ] {
            let result = system_tool("icacls.exe")
                .current_dir(&f.root)
                .args([path, "/deny", "*S-1-1-0:(RD)", "/L"])
                .output()
                .unwrap();
            assert!(result.status.success(), "failed to prepare ACL fixture");
        }
        let root = f.handle();
        let mut builder = Builder::lab();
        let (mut session, rows) = cold(&root, None, Some(&mut builder), |_| {}).unwrap();
        assert_eq!(
            rows.map(|r| r.size),
            [Size::Partial(bytes), Size::Denied, Size::Complete(0)]
        );
        assert_eq!((rows[0].denied, rows[0].skipped), (1, 1));
        assert!(matches!(
            builder.finish_report(rows),
            Ok(Outcome::Summary(_))
        ));
        let (_, hit) = session.read(|_, _| {}).unwrap();
        assert!(!hit);
        println!("LAB_FS acl child=partial root=denied empty=zero cached={hit}");
        drop(session);
        drop(root);
        let path = f.root.clone();
        drop(f);
        assert!(!path.try_exists().unwrap(), "fixture cleanup");
    }

    #[test]
    fn native_ordinary_file_cannot_replace_directory_for_listing() {
        let mut f = Fixture::create("type");
        let root = f.handle();
        let session = Session::start(&root, None, &UNINTERRUPTED).unwrap();
        let first = f.branch(0);
        let moved = f.root.join("saved");
        fs::rename(&first, &moved).unwrap();
        f.dirs.push(moved);
        f.write(first, 4096);
        assert!(Branch::start(&session.folder, 0, session.volume, session.anchors[0]).is_err());
        assert!(Session::start(&root, None, &UNINTERRUPTED).is_err());
    }

    #[test]
    fn native_long_unicode_components_are_measured_by_handle() {
        use std::os::windows::ffi::OsStrExt;
        let mut f = Fixture::create("unicode");
        let name = "Ёж📁".repeat(48);
        let sub = f.dir(&f.branch(0), &name);
        let file = sub.join(format!("{}.bin", "данные".repeat(22)));
        assert!(file.as_os_str().encode_wide().count() > 260);
        let bytes = f.write(file, 16384);
        let root = f.handle();
        let mut builder = Builder::lab();
        let (_session, rows) = cold(&root, None, Some(&mut builder), |_| {}).unwrap();
        let snapshot = builder.finish(rows).unwrap();
        assert_eq!(snapshot.folders()[4].name(), name);
        assert_eq!(snapshot.folders()[4].total(), bytes);
        println!("LAB_FS unicode long_path=true");
    }

    #[test]
    fn native_short_first_page_continues_without_skips_or_duplicates() {
        let mut f = Fixture::create("pages");
        let parent = f.branch(0);
        let mut names = std::collections::BTreeSet::new();
        let mut expected = 0;
        for i in 0..180 {
            let name = format!("{i:03}-{}.bin", "я".repeat(12 + i % 88));
            expected += f.write(parent.join(&name), 4096 + i);
            assert!(names.insert(name.encode_utf16().collect::<Vec<_>>()));
        }
        let root = f.handle();
        let session = Session::start(&root, None, &UNINTERRUPTED).unwrap();
        let mut branch =
            Branch::start(&session.folder, 0, session.volume, session.anchors[0]).unwrap();
        let cursor = &mut branch.stack[0];
        let mut pages = 0;
        let mut buf = [0u16; 255];
        loop {
            cursor.page.0.fill(0xff);
            if !cursor.refill(true).unwrap() {
                break;
            }
            assert_eq!(cursor.offset, if pages == 0 { 12288 } else { 0 });
            pages += 1;
            assert!(pages <= 182);
            let mut rest = &cursor.page.0[cursor.offset..];
            while !rest.is_empty() {
                let (_, name) = records::next(&mut rest, &mut buf).unwrap();
                if !matches!(name, [46] | [46, 46]) {
                    assert!(names.remove(name));
                }
            }
        }
        assert!(pages >= 3 && names.is_empty());
        drop(branch);
        drop(session);
        let (_, rows) = cold(&root, None, None, |_| {}).unwrap();
        assert_eq!(rows[0].visited, 180);
        assert_eq!(rows[0].size, Size::Complete(expected));
        println!("LAB_PAGE mixed=180 pages={pages} bytes={expected}");
    }

    #[test]
    fn native_siblings_reuse_a_single_clean_page() {
        let mut f = Fixture::create("reuse");
        let parent = f.branch(0);
        let mut expected = 0;
        for i in 0..64 {
            let folder = f.dir(&parent, &format!("dir{i:02}"));
            if i % 2 == 0 {
                expected += f.write(folder.join("data.bin"), 4096);
            }
            drop(fs::read_dir(folder).unwrap());
        }
        let root = f.handle();
        PAGE_ALLOCS.set(0);
        let mut outline = Builder::lab();
        let (_session, rows) = cold(&root, None, Some(&mut outline), |row| {
            if row.is_none() {
                PAGE_ALLOCS.set(0);
            }
        })
        .unwrap();
        assert_eq!(rows[0].visited, 96);
        assert_eq!(rows[0].size, Size::Complete(expected));
        let snapshot = outline.finish(rows).unwrap();
        assert_eq!(snapshot.folders()[1].children().len(), 64);
        assert_eq!(
            snapshot.folders()[4..]
                .iter()
                .filter(|n| n.total() == 0)
                .count(),
            32
        );
        assert_eq!(PAGE_ALLOCS.get(), 4); // 3 root pages + 1 sibling page.
        println!("LAB_PAGES directories=67 allocations=4 entries=96");
    }

    #[test]
    fn native_cancellation_revokes_session_and_warm_cache() {
        let f = Fixture::create("cancel");
        let root = f.handle();
        let stop = AtomicBool::new(false);
        let (mut session, _) = cold_with(
            &root,
            None,
            &stop,
            Schedule::default(),
            None,
            &mut |_| {},
            |_| {},
        )
        .unwrap();
        stop.store(true, Ordering::Release);
        assert_eq!(
            session.read(|_, _| panic!("cancelled")),
            Err("scan cancelled")
        );
        assert_eq!(
            session.read(|_, _| panic!("revoked")),
            Err("session revoked")
        );
        assert!(matches!(
            Session::start(&root, None, &stop),
            Err("scan cancelled")
        ));
    }

    #[test]
    fn native_resource_profile() {
        if !resources::isolated() {
            return;
        }
        let hosted = std::env::var("FOLDER_METER_CHECK_RUNNER_VOLUME").as_deref() == Ok("1");
        if resources::flat_child() {
            flat::run(hosted);
            println!("LAB_RES done");
            return;
        }
        if resources::large_child() {
            large::run(hosted);
            siblings::run(hosted);
            println!("LAB_RES done");
            return;
        }
        let mut f = Fixture::create("resources");
        let parent = f.branch(0);
        let mut deep = parent.clone();
        for _ in 0..16 {
            deep = f.dir(&deep, "a");
        }
        let mut big = 0;
        for i in 0..512 {
            big += f.write(deep.join(format!("item-{i:03}")), 4096);
        }
        for i in 0..48 {
            f.dir(&parent, &format!("z{i:02}"));
        }
        let small = f.write(f.branch(1).join("small.bin"), 4096);
        // Finish creation-time updates on deep directories before the watch.
        for path in f.dirs.iter().rev() {
            drop(fs::read_dir(path).unwrap());
        }
        let root = f.handle();
        let target = hosted.then(|| device().expect("runner drive"));
        // SAFETY: only the dedicated test worker enters background mode.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN).unwrap() };
        let scan = |meter: &mut resources::Meter| {
            let mut outline = Builder::lab();
            let (mut session, rows) = cold(&root, target, Some(&mut outline), |row| {
                if matches!(row, Some((1, _))) {
                    meter.observe();
                }
            })
            .unwrap();
            assert_eq!(
                rows.map(|r| r.size),
                [
                    Size::Complete(big),
                    Size::Complete(small),
                    Size::Complete(0)
                ]
            );
            assert_eq!(rows.map(|r| r.visited), [576, 1, 0]);
            assert_eq!(
                session.read(|_, _| panic!("expected hit")).unwrap(),
                (rows, true)
            );
            session.boundary().unwrap();
            drop(session);
            assert_eq!(outline.finish(rows).unwrap().folders().len(), 68);
        };
        let mut warm = resources::Meter::start();
        for _ in 0..3 {
            scan(&mut warm);
        }
        drop(warm);
        let duration = Duration::from_secs(if hosted && !cfg!(debug_assertions) {
            60
        } else {
            1
        });
        let mut meter = resources::Meter::start();
        let mut runs = 0;
        while meter.elapsed() < duration {
            scan(&mut meter);
            runs += 1;
            meter.observe();
        }
        meter.finish("scan", runs);
        let mut meter = resources::Meter::start();
        for _ in 0..100 {
            let session = Session::start(&root, target, &UNINTERRUPTED).unwrap();
            meter.observe();
            drop(session);
        }
        meter.finish("watch_drop", 100);
        let mut meter = resources::Meter::start();
        for _ in 0..100 {
            let stop = AtomicBool::new(false);
            let mut delivered = 0;
            let result = cold_with(
                &root,
                target,
                &stop,
                FIXED_ORDER,
                None,
                &mut |_| {},
                |event| {
                    if let Some((i, _)) = event {
                        assert_eq!(i, 1);
                        delivered += 1;
                        meter.observe();
                        stop.store(true, Ordering::Release);
                    }
                },
            );
            assert!(matches!(result, Err("scan cancelled")));
            assert_eq!(delivered, 1);
        }
        meter.finish("cancel", 100);
        println!("LAB_RES done");
    }

    #[test]
    fn native_nested_allocation_fairness_and_warm_return() {
        let mut f = Fixture::create("sizes");
        let a = f.branch(0);
        let b = f.branch(1);
        let nested = f.dir(&a, "Вложенная-📁");
        let mut big = f.write(nested.join("файл.bin"), 8192);
        // Force multiple 16 KiB pages and a scheduler rotation.
        for n in 0..300 {
            big += f.write(a.join(format!("data-{n:03}.bin")), 4096);
        }
        let small = f.write(b.join("sample.bin"), 4096);
        let root = f.handle();
        // CI exercises the same real D: query at each boundary. Reading
        // directory contents remains restricted to the temporary fixture.
        let target = (std::env::var("FOLDER_METER_CHECK_RUNNER_VOLUME").as_deref() == Ok("1"))
            .then(|| device().expect("runner drive"));
        let samples = if cfg!(debug_assertions) { 1 } else { 100 };
        // Warm both paths once, then alternate AB/BA on the same tree. Each
        // run creates its own watch and empty cache. Include retries in timing.
        let mut times = [[const { Vec::new() }; 3], [const { Vec::new() }; 3]];
        let mut retries = [0; 2];
        let plans = [Schedule::ShortStart, FIXED_ORDER];
        for pair in 0..=samples {
            for turn in 0..2 {
                let plan = (pair + turn) % 2;
                let start = Instant::now();
                let mut order = Vec::with_capacity(3);
                let mut resets = 0;
                let (mut session, rows) = cold_with(
                    &root,
                    target,
                    &UNINTERRUPTED,
                    plans[plan],
                    None,
                    &mut |_| {},
                    |event| match event {
                        Some((i, _)) => order.push((i, start.elapsed())),
                        None => {
                            order.clear();
                            resets += 1;
                        }
                    },
                )
                .unwrap();
                let elapsed = start.elapsed();
                assert_eq!(
                    rows.map(|r| r.size),
                    [
                        Size::Complete(big),
                        Size::Complete(small),
                        Size::Complete(0)
                    ]
                );
                assert_eq!(rows[0].visited, 302);
                assert_eq!(order.iter().map(|x| x.0).collect::<Vec<_>>(), [1, 2, 0]);
                let now = Instant::now();
                let (again, hit) = session.read(|_, _| panic!("revisited a branch")).unwrap();
                let warm = now.elapsed();
                assert!(hit);
                assert_eq!(again, rows);
                if pair == 0 {
                    println!(
                        "LAB_SETUP plan={:?} retries={resets} first_ns={} all_ns={}",
                        plans[plan],
                        order[0].1.as_nanos(),
                        elapsed.as_nanos()
                    );
                } else {
                    retries[plan] += resets;
                    times[plan][0].push(order[0].1);
                    times[plan][1].push(elapsed);
                    times[plan][2].push(warm);
                }
            }
        }
        for (index, series) in times.into_iter().enumerate() {
            let plan = plans[index];
            println!("LAB_BATCH plan={plan:?} retries={}", retries[index]);
            for (stage, mut values) in ["first", "all", "warm"].into_iter().zip(series) {
                values.sort_unstable();
                let p = |rank: usize| values[(rank * values.len()).div_ceil(100) - 1].as_nanos();
                println!(
                    "LAB_TIMING plan={plan:?} stage={stage} files=302 n={samples} p50_ns={} p95_ns={} max_ns={}",
                    p(50),
                    p(95),
                    p(100)
                );
            }
        }
        // Cancellation of a still-pending watch must release its share.
        fs::remove_dir(f.branch(2)).unwrap();
    }

    #[test]
    fn native_snapshot_matches_nested_files_and_survives_closed_handles() {
        let mut f = Fixture::create("report");
        let a = f.branch(0);
        let b = f.dir(&a, "Код");
        let c = f.dir(&b, "Тесты");
        let direct = f.write(a.join("root.txt"), 8192);
        let nested = f.write(c.join("child.txt"), 16384);
        let snapshot = {
            let root = f.handle();
            let mut builder = Builder::lab();
            let mut resets = 0;
            let (_session, rows) = cold(&root, None, Some(&mut builder), |e| {
                if e.is_none() {
                    resets += 1
                }
            })
            .unwrap();
            println!("LAB_SNAPSHOT resets={resets}");
            assert!(resets <= 2);
            builder.finish(rows).unwrap()
        };
        drop(f);
        let folders = snapshot.folders();
        assert_eq!(folders.len(), 6);
        assert_eq!(folders[1].total(), direct + nested);
        assert_eq!(folders[1].direct(), direct);
        let child = folders[1].children()[0];
        let grandchild = folders[child].children()[0];
        assert_eq!(folders[child].name(), "Код");
        assert_eq!(folders[grandchild].name(), "Тесты");
        assert_eq!(folders[grandchild].direct(), nested);
        assert_eq!(folders[grandchild].parent(), Some((child, 0)));
    }

    #[test]
    fn native_initial_confirmation_rejects_replacement_before_watch() {
        let mut f = Fixture::create("beforewatch");
        f.write(f.branch(0).join("item-before-watch.bin"), 4096);
        let root = f.handle();
        let lab = open(Some(&root), LAB, true).unwrap();
        let parent = for_listing(&lab).unwrap();
        let vol = identify(&parent, true).unwrap().VolumeSerialNumber;
        let batch = [0, 1, 2].map(|i| discover(&parent, i, vol, None, || Ok(())).unwrap());
        let anchors = batch.each_ref().map(|(entry, _)| *entry);
        drop(batch);
        let moved = f.root.join("moved");
        fs::rename(f.branch(0), &moved).unwrap();
        fs::create_dir(f.branch(0)).unwrap();
        // The replacement predates the watch. No notification may be needed
        // to detect it. Do not reopen either directory or read a file.
        PINNED_OPENS.set([0, 0]);
        LISTING_OPENS.set(0);
        ITEM_OPENS.set(0);
        let result = confirm_roots(&parent, vol, &anchors, || Ok(()));
        fs::remove_dir(f.branch(0)).unwrap();
        fs::rename(&moved, f.branch(0)).unwrap();
        assert_eq!(result.err(), Some("measurement root changed"));
        assert_eq!(PINNED_OPENS.get(), [0, 0]);
        assert_eq!(LISTING_OPENS.get(), 0);
        assert_eq!(ITEM_OPENS.get(), 0);
        println!("LAB_ANCHOR pre_watch_swap=rejected listings=0 files=0");
    }

    #[test]
    fn native_expired_drive_setup_cannot_start_discovery() {
        let f = Fixture::create("expired-drive");
        let root = f.handle();
        PINNED_OPENS.set([0, 0]);
        METADATA_READS.set(0);
        let expired = Instant::now() - Duration::from_secs(12);
        let result = Session::start_matching(&root, None, &UNINTERRUPTED, expired, None);
        assert_eq!(result.err(), Some("lab deadline"));
        assert_eq!(PINNED_OPENS.get(), [0, 0]);
        assert_eq!(METADATA_READS.get(), 0);
    }

    #[test]
    fn native_escape_during_first_directory_open() {
        use crate::demo;
        use folder_meter::{lab::LabLevel, progress::Change};
        use std::sync::{OnceLock, mpsc};
        use windows::{
            Win32::{System::Threading::GetCurrentThreadId, UI::WindowsAndMessaging::*},
            core::w,
        };

        const PING: u32 = WM_APP + 73;
        static UI: OnceLock<u32> = OnceLock::new();
        static DONE: OnceLock<mpsc::Sender<()>> = OnceLock::new();
        static START: OnceLock<Instant> = OnceLock::new();
        static CLOSED: AtomicBool = AtomicBool::new(false);

        fn delayed_return() {
            START.set(Instant::now()).unwrap();
            METADATA_READS.set(0);
            LISTING_OPENS.set(0);
            ITEM_OPENS.set(0);
            // Model a synchronous open that cannot observe cancellation.
            // Keep the real directory handle live until control returns.
            std::thread::sleep(Duration::from_millis(650));
            // SAFETY: the hidden window created the test thread's queue.
            unsafe { PostThreadMessageW(*UI.get().unwrap(), PING, WPARAM(0), LPARAM(0)).unwrap() };
            std::thread::sleep(Duration::from_millis(1869));
            assert!(
                CLOSED.load(Ordering::Acquire),
                "UI waited on a stalled open"
            );
        }
        fn scan(
            schedule: Schedule,
            _: &mut dyn FnMut(Change),
            stop: &AtomicBool,
            _: &mut dyn FnMut(u32),
        ) -> Check<Outcome> {
            let f = Fixture::create("open-stall");
            let root = f.handle();
            AFTER_OPEN.set(Some(delayed_return));
            let result = cold_with(
                &root,
                None,
                stop,
                schedule,
                None,
                &mut |_| panic!("late count"),
                |_| panic!("late row"),
            );
            assert_eq!(result.err(), Some("scan cancelled"));
            assert_eq!(
                (METADATA_READS.get(), LISTING_OPENS.get(), ITEM_OPENS.get()),
                (0, 0, 0)
            );
            drop(root);
            f.close_and_check();
            DONE.get().unwrap().send(()).unwrap();
            Err("scan cancelled")
        }
        let (send, wait) = mpsc::channel();
        DONE.set(send).unwrap();
        // SAFETY: only our own hidden control. No global input or Explorer.
        let h = unsafe {
            let h = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("open stall test"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            UI.set(GetCurrentThreadId()).unwrap();
            h
        };
        let mut keys = 0;
        let mut sent = None;
        demo::pump(h, Some((scan, LabLevel::ROOT)), |msg| {
            if msg.message == PING && msg.hwnd.0.is_null() {
                let preview = demo::test_preview();
                assert!(preview.slow_start);
                assert_eq!(preview.rows, [Size::Pending; 3]);
                sent = Some(Instant::now());
                // SAFETY: both messages target the live control on this thread.
                unsafe {
                    PostMessageW(Some(h), WM_KEYDOWN, WPARAM(116), LPARAM(0)).unwrap();
                    PostMessageW(Some(h), WM_KEYDOWN, WPARAM(27), LPARAM(0)).unwrap();
                }
                return true;
            }
            if msg.hwnd == h && msg.message == WM_KEYDOWN {
                assert_eq!(msg.wParam.0, [116, 27][keys]);
                keys += 1;
            }
            false
        })
        .unwrap();
        let escape_us = sent.unwrap().elapsed().as_micros();
        let closed_ms = START.get().unwrap().elapsed().as_millis();
        assert_eq!(keys, 2);
        // SAFETY: check the lifetime of the test window we created.
        assert!(!unsafe { IsWindow(Some(h)) }.as_bool());
        CLOSED.store(true, Ordering::Release);
        wait.recv_timeout(Duration::from_secs(8)).unwrap();
        println!(
            "LAB_STALL injected_ms=2519 closed_ms={closed_ms} keys_to_close_us={escape_us} slow=true after_cancel_queries=0 rows=0 cleanup=ok"
        );
    }

    #[test]
    fn native_initial_confirmation_checks_change_and_cancellation() {
        let f = Fixture::create("anchorcheck");
        let root = f.handle();
        let lab = open(Some(&root), LAB, true).unwrap();
        let parent = for_listing(&lab).unwrap();
        let vol = identify(&parent, true).unwrap().VolumeSerialNumber;
        for stop_at in 0..=10 {
            let batch = [0, 1, 2].map(|i| discover(&parent, i, vol, None, || Ok(())).unwrap());
            let mut anchors = batch.each_ref().map(|(entry, _)| *entry);
            drop(batch);
            let steps = std::cell::Cell::new(0);
            let stop = AtomicBool::new(false);
            if stop_at == 0 {
                // Invalidate only the recorded change time, preserving ID and name.
                anchors[2].change ^= 1;
            }
            LISTING_OPENS.set(0);
            let result = confirm_roots(&parent, vol, &anchors, || {
                steps.set(steps.get() + 1);
                stop.store(steps.get() == stop_at, Ordering::Release);
                check_cancelled(&stop)
            });
            if stop_at == 0 {
                assert_eq!(result.err(), Some("measurement root changed"));
            } else {
                assert_eq!(result.err(), Some("scan cancelled"));
                assert_eq!(steps.get(), stop_at);
            }
            assert_eq!(LISTING_OPENS.get(), 0);
        }
        println!("LAB_ANCHOR cancellations=10 changed_stamp=rejected listings=0");
    }

    #[test]
    fn native_confirmed_roots_are_single_use_and_released_on_cancel() {
        let mut f = Fixture::create("singleuse");
        let bytes = f.write(f.branch(0).join("item-root.bin"), 8192);
        let root = f.handle();
        let stop = AtomicBool::new(false);
        PINNED_OPENS.set([0, 0]);
        let mut session = Session::start(&root, None, &stop).unwrap();
        assert_eq!(PINNED_OPENS.get(), [1, 2]);
        assert!(session.confirmed.iter().all(Option::is_some));
        PINNED_OPENS.set([0, 0]);
        let (rows, hit) = session.read(|_, _| {}).unwrap();
        assert!(!hit);
        assert_eq!(rows[0].size, Size::Complete(bytes));
        // Only the final independent confirmation opens this name again.
        assert_eq!(PINNED_OPENS.get()[1], 1);
        assert!(session.confirmed.iter().all(Option::is_none));
        assert_eq!(session.cached().unwrap(), Some(rows));
        assert_eq!(PINNED_OPENS.get()[1], 2);
        drop(session);
        let mut cancelled = Session::start(&root, None, &stop).unwrap();
        stop.store(true, Ordering::Release);
        assert_eq!(
            cancelled.read(|_, _| panic!("late row")),
            Err("scan cancelled")
        );
        assert!(cancelled.confirmed.iter().all(Option::is_none));
    }

    #[test]
    fn native_confirmed_handle_cannot_list_a_moved_folder() {
        let mut f = Fixture::create("staleanchor");
        f.write(f.branch(0).join("item-original.bin"), 4096);
        let root = f.handle();
        let mut session = Session::start(&root, None, &UNINTERRUPTED).unwrap();
        let original = session.confirmed[0].take();
        assert!(original.is_some());
        let moved = f.root.join("moved");
        fs::rename(f.branch(0), &moved).unwrap();
        fs::create_dir(f.branch(0)).unwrap();
        ITEM_OPENS.set(0);
        let result = session.start_branch(0, original.as_ref());
        drop(original);
        fs::remove_dir(f.branch(0)).unwrap();
        fs::rename(moved, f.branch(0)).unwrap();
        assert_eq!(result.err(), Some("directory membership changed"));
        assert!(session.read(|_, _| panic!("stale result")).is_err());
        assert_eq!(ITEM_OPENS.get(), 0);
        assert!(session.confirmed.iter().all(Option::is_none));
        println!("LAB_REUSE moved=rejected opened_files=0");
    }

    #[test]
    fn native_retry_discovery_respects_elapsed_time_and_cancellation() {
        let f = Fixture::create("retrybudget");
        let root = f.handle();
        let stop = AtomicBool::new(false);
        for (elapsed, expected) in [(Duration::from_millis(120), 2), (DISCOVERY_BUDGET, 1)] {
            let session = Session::start(&root, None, &stop).unwrap();
            PINNED_OPENS.set([0, 0]);
            session.prepare_retry(Instant::now() - elapsed).unwrap();
            // Confirm once in both cases. Only the unexpired case can list.
            assert_eq!(PINNED_OPENS.get()[1], expected);
        }
        let session = Session::start(&root, None, &stop).unwrap();
        PINNED_OPENS.set([0, 0]);
        stop.store(true, Ordering::Release);
        assert_eq!(session.prepare_retry(Instant::now()), Err("scan cancelled"));
        assert_eq!(PINNED_OPENS.get()[1], 0);
    }

    #[test]
    fn native_retry_discovery_skips_files_and_rejects_replaced_roots() {
        let mut f = Fixture::create("directoryonly");
        let dir = f.dir(&f.branch(0), "nested");
        let bytes = f.write(dir.join("item-control.bin"), 8192);
        let root = f.handle();
        let session = Session::start(&root, None, &UNINTERRUPTED).unwrap();
        ITEM_OPENS.set(0);
        session.prepare_retry(Instant::now()).unwrap();
        assert_eq!(ITEM_OPENS.get(), 0);
        let (session, rows) = cold(&root, None, None, |_| {}).unwrap();
        assert_eq!(rows[0].size, Size::Complete(bytes));
        assert!(ITEM_OPENS.get() > 0);
        let saved = f.root.join("saved");
        fs::rename(f.branch(0), &saved).unwrap();
        fs::create_dir(f.branch(0)).unwrap();
        ITEM_OPENS.set(0);
        let result = session.prepare_retry(Instant::now());
        fs::remove_dir(f.branch(0)).unwrap();
        fs::rename(saved, f.branch(0)).unwrap();
        assert!(result.is_err());
        assert_eq!(ITEM_OPENS.get(), 0);
        println!("LAB_REFRESH file_opens=0 replaced=rejected");
    }

    #[test]
    fn native_report_skips_cache_benchmark_but_rejects_late_changes() {
        let mut f = Fixture::create("finish");
        let path = f.branch(0).join("item-final.bin");
        f.write(path.clone(), 8192);
        let root = f.handle();
        let outputs = || {
            [
                Output::Report(Builder::lab()),
                Output::Text,
                Output::CacheProbe,
            ]
        };
        for mut output in outputs() {
            let report = matches!(output, Output::Report(_));
            let probe = matches!(output, Output::CacheProbe);
            let (session, rows) = cold(&root, None, output.outline(), |_| {}).unwrap();
            PINNED_OPENS.set([0, 0]);
            ITEM_OPENS.set(0);
            LISTING_OPENS.set(0);
            let result = finish_scan(session, rows, output).unwrap();
            if report {
                let Some(Outcome::Full(snapshot)) = result else {
                    panic!("missing full report")
                };
                assert_eq!(rows[0].size, Size::Complete(snapshot.folders()[1].total()));
            } else {
                assert!(result.is_none());
            }
            assert_eq!(PINNED_OPENS.get()[1], u32::from(probe));
            assert_eq!((ITEM_OPENS.get(), LISTING_OPENS.get()), (0, 0));
        }
        let (mut session, rows) = cold(&root, None, None, |_| {}).unwrap();
        session.cache = Some(Cache::default());
        ITEM_OPENS.set(0);
        assert_eq!(
            finish_scan(session, rows, Output::CacheProbe).err(),
            Some("cache mismatch")
        );
        assert_eq!(ITEM_OPENS.get(), 0);
        for mut output in outputs() {
            let (session, rows) = cold(&root, None, output.outline(), |_| {}).unwrap();
            let mut writer = OpenOptions::new().append(true).open(&path).unwrap();
            writer.write_all(&[1; 4096]).unwrap();
            drop(writer);
            assert_eq!(session.watch.wait(2000), Err(super::super::watch::CHANGED));
            assert_eq!(
                finish_scan(session, rows, output).err(),
                Some(super::super::watch::CHANGED)
            );
        }
        println!(
            "LAB_FINISH report_reopens=0 text_reopens=0 probe_reopens=1 cache_miss_rescans=0 late_write=rejected modes=3"
        );
    }

    #[test]
    fn native_cache_reopen_cancelled_before_further_queries() {
        static STOP: AtomicBool = AtomicBool::new(false);
        let mut f = Fixture::create("cache-stop");
        f.write(f.branch(0).join("item-cache.bin"), 8192);
        let root = f.handle();
        let (mut session, _) = cold_with(
            &root,
            None,
            &STOP,
            Schedule::default(),
            None,
            &mut |_| {},
            |_| {},
        )
        .unwrap();
        PINNED_OPENS.set([0, 0]);
        LISTING_OPENS.set(0);
        ITEM_OPENS.set(0);
        AFTER_OPEN.set(Some(|| {
            METADATA_READS.set(0);
            STOP.store(true, Ordering::Release);
        }));
        assert_eq!(session.cached(), Err("scan cancelled"));
        assert_eq!(PINNED_OPENS.get(), [0, 1]);
        assert_eq!(
            (METADATA_READS.get(), LISTING_OPENS.get(), ITEM_OPENS.get()),
            (0, 0, 0)
        );
        assert_eq!(session.cached(), Err("session revoked"));
        drop(session);
        drop(root);
        f.close_and_check();
    }

    #[test]
    fn native_first_directory_notification_stages() {
        // Distinguish delayed index updates from notifications explicitly
        // triggered by the writer. Never infer the writer from an event.
        let mut f = Fixture::create("stages");
        let root_path = f.branch(0);
        for name in ["meta-first", "list-first"] {
            let dir = f.dir(&root_path, name);
            f.write(dir.join("payload.bin"), 8192);
        }
        let root = f.handle();
        let session = Session::start(&root, None, &UNINTERRUPTED).unwrap();
        let branch = Branch::start(&session.folder, 0, session.volume, session.anchors[0]).unwrap();
        let parent = &branch.stack[0].handle;
        for name in ["meta-first", "list-first"] {
            for pass in 1..=2 {
                let entry = lookup(parent, name, true).unwrap();
                let watch = Watch::start(parent).unwrap();
                let mut first = None;
                let mut checkpoint = |stage| {
                    if first.is_none() {
                        match watch.wait(10) {
                            Ok(()) => {}
                            Err(super::super::watch::CHANGED) => first = Some(stage),
                            Err(reason) => panic!("unexpected notification: {reason}"),
                        }
                    }
                };
                checkpoint("before");
                let mut buf = [0; 256];
                let meta = native_open(Request::Metadata {
                    parent: Some(parent),
                    name: wide_name(name, &mut buf).unwrap(),
                    directory: true,
                })
                .unwrap();
                checkpoint("open");
                let actual = observe(&meta, entry, session.volume, true).unwrap();
                checkpoint("observe");
                let listing = for_listing(&meta).unwrap();
                checkpoint("listing");
                let mut cursor = Frame::new(listing, actual, 0, None);
                assert!(cursor.refill(false).unwrap());
                checkpoint("refill");
                if name == "meta-first" {
                    drop(meta);
                    checkpoint("close_meta");
                    drop(cursor);
                } else {
                    drop(cursor);
                    checkpoint("close_listing");
                    drop(meta);
                }
                checkpoint("last_close");
                let after = lookup(parent, name, true).unwrap();
                assert_eq!(after.id, entry.id);
                println!(
                    "LAB_STAGE {name} pass={pass} mismatch={} updated={} first={}",
                    actual.change != entry.change,
                    after.change != entry.change,
                    first.unwrap_or("none")
                );
            }
        }
        let watch = Watch::start(parent).unwrap();
        let mut writer = OpenOptions::new()
            .append(true)
            .open(root_path.join("meta-first").join("payload.bin"))
            .unwrap();
        writer.write_all(&[1; 4096]).unwrap();
        drop(writer);
        assert_eq!(watch.wait(2000), Err(super::super::watch::CHANGED));
    }

    #[test]
    fn native_repeated_names_keep_each_levels_totals_and_bars() {
        use folder_meter::lab::LAST_LEVEL;

        let mut f = Fixture::create("levels");
        let mut branches = NAMES.map(|name| f.root.join(LAB).join(name));
        let mut allocated = Vec::new();
        for depth in 0..=LAST_LEVEL {
            if depth > 0 {
                branches = NAMES.map(|name| f.dir(&branches[1], name));
            }
            // Same leaf name at every level, with distinct lengths. Read back
            // allocation independently so cluster size is not assumed.
            let size = f.write(
                branches[2].join("sample.bin"),
                (usize::from(depth) + 1) * 4096,
            );
            assert!(size > 0);
            allocated.push(size);
        }
        let scan_levels = |fresh: bool| {
            let root = f.handle();
            let mut builder = Builder::lab();
            let mut resets = 0;
            let started = Instant::now();
            let (session, rows) = cold(&root, None, Some(&mut builder), |event| {
                resets += usize::from(event.is_none());
            })
            .unwrap();
            let Some(Outcome::Full(snapshot)) =
                finish_scan(session, rows, Output::Report(builder)).unwrap()
            else {
                panic!("missing nested report")
            };
            println!(
                "LAB_DEPTH fresh={fresh} resets={resets} snapshot=true us={}",
                started.elapsed().as_micros()
            );
            snapshot
        };
        // Both the unprepared tree and the stable tree must succeed.
        let fresh = scan_levels(true);
        for dir in f.dirs.iter().rev() {
            drop(fs::read_dir(dir).unwrap());
        }
        let stable = scan_levels(false);
        let temp = f.root.clone();
        drop(f);
        assert!(!temp.try_exists().unwrap());
        verify_levels(&fresh, &allocated);
        verify_levels(&stable, &allocated);
        super::indicators::verify_nested(&fresh, &allocated);
        println!(
            "LAB_LEVELS views={} bars={} cleanup=ok",
            allocated.len(),
            stable.folders().len() - 1
        );
    }

    fn verify_levels(snapshot: &folder_meter::snapshot::Snapshot, allocated: &[u128]) {
        let folders = snapshot.folders();
        assert_eq!(folders.len(), 1 + 3 * allocated.len());
        let mut parent = 0;
        for (depth, &own) in allocated.iter().enumerate() {
            let below: u128 = allocated[depth + 1..].iter().sum();
            let total = own + below;
            let node = &folders[parent];
            assert_eq!(node.depth() as usize, depth);
            assert_eq!(node.total(), total);
            assert_eq!(node.children().len(), 3);
            let mut next = None;
            for (slot, &name) in NAMES.iter().enumerate() {
                let (row, &id) = node
                    .children()
                    .iter()
                    .enumerate()
                    .find(|&(_, &id)| folders[id].name() == name)
                    .unwrap();
                let expected = [0, below, own][slot];
                assert_eq!(folders[id].parent(), Some((parent, row)));
                assert_eq!(folders[id].total(), expected);
                let bar = snapshot.child_bar(parent, row, 112).unwrap();
                assert!(!bar.approximate);
                assert_eq!(u128::from(bar.pixels), (112 * expected + total / 2) / total);
                if slot == 1 {
                    next = Some(id);
                }
            }
            parent = next.unwrap();
        }
        assert!(folders[parent].children().is_empty());
    }

    #[test]
    fn native_ntfs_report_reaches_ui_channel_with_verified_totals() {
        use folder_meter::progress::{Job, Update};
        let (wake, wait) = std::sync::mpsc::channel();
        let mut job = Job::start(
            |schedule, emit, stop, progress| {
                let mut f = Fixture::create("channel");
                let parent = f.branch(0);
                let dir = f.dir(&parent, "Projects");
                let expected = f.write(dir.join("data.txt"), 16384);
                let root = f.handle();
                let mut builder = Builder::lab();
                let (session, rows) = cold_with(
                    &root,
                    None,
                    stop,
                    schedule,
                    Some(&mut builder),
                    progress,
                    emit,
                )?;
                let Some(Outcome::Full(snapshot)) =
                    finish_scan(session, rows, Output::Report(builder))?
                else {
                    return Err("missing full report");
                };
                assert_eq!(snapshot.folders()[1].total(), expected);
                Ok(Outcome::Full(snapshot))
            },
            Schedule::Refresh([false, true, true]),
            move || {
                let _ = wake.send(());
            },
        )
        .unwrap();
        loop {
            wait.recv_timeout(job.remaining()).unwrap();
            if let Update::Ready(snapshot) = job.poll().unwrap() {
                let nodes = snapshot.folders();
                assert_eq!(nodes.len(), 5);
                assert_eq!(nodes[4].name(), "Projects");
                assert_eq!(nodes[1].total(), nodes[4].direct());
                assert_eq!(nodes[2].total(), 0);
                break;
            }
        }
    }

    #[test]
    fn native_continuous_changes_stop_after_three_attempts() {
        let mut f = Fixture::create("busy");
        let file = f.branch(0).join("active.bin");
        f.write(file.clone(), 4096);
        let root = f.handle();
        let mut attempts = 0;
        let mut resets = 0;
        let mut builder = Builder::lab();
        let result = cold_with(
            &root,
            None,
            &UNINTERRUPTED,
            FIXED_ORDER,
            Some(&mut builder),
            &mut |_| {},
            |event| match event {
                Some((0, _)) => {
                    attempts += 1;
                    // The first row has already been read. Invalidate it on
                    // every attempt without changing the root identities.
                    let mut out = OpenOptions::new().append(true).open(&file).unwrap();
                    out.write_all(&[1; 4096]).unwrap();
                    drop(out);
                    std::thread::sleep(Duration::from_millis(30));
                }
                None => resets += 1,
                _ => {}
            },
        );
        assert!(matches!(result, Err("frequent tree changes")));
        assert_eq!((attempts, resets), (3, 2));
    }

    #[test]
    fn native_change_revokes_even_without_root_rename() {
        let mut f = Fixture::create("watch");
        let sub = f.dir(&f.branch(0), "child");
        let path = sub.join("mutable.bin");
        f.write(path.clone(), 4096);
        let root = f.handle();
        let (mut session, _) = cold(&root, None, None, |_| {}).unwrap();
        let mut file = OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(&[1; 8192]).unwrap();
        drop(file);
        let deadline = Instant::now() + Duration::from_secs(2);
        while session.watch.check().is_ok() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(session.watch.check().is_err());
        assert!(
            session
                .read(|_, _| panic!("published stale result"))
                .is_err()
        );
    }
    #[test]
    fn native_renamed_root_rejects_cached_sizes() {
        let f = Fixture::create("rename");
        let root = f.handle();
        let (mut session, _) = cold(&root, None, None, |_| {}).unwrap();
        let lab = f.root.join(LAB);
        let other = f.root.join("moved");
        fs::rename(&lab, &other).unwrap();
        let invalid = session.read(|_, _| panic!("published moved root"));
        fs::rename(&other, &lab).unwrap();
        assert!(invalid.is_err());
        assert_eq!(
            session.read(|_, _| panic!("reused revoked session")),
            Err("session revoked")
        );
    }

    fn mock_volume(id: u32) -> Volume {
        Volume::parse(
            &format!("\\Device\\HarddiskVolume{id}\0\0")
                .encode_utf16()
                .collect::<Vec<_>>(),
        )
        .unwrap()
    }

    // One thread-local reply per test. No real mappings or drive letters change.
    struct SimulatedDrive;
    impl SimulatedDrive {
        fn set(value: Check<Volume>) -> Self {
            volume::SIMULATED.set(Some(value));
            Self
        }
    }
    impl Drop for SimulatedDrive {
        fn drop(&mut self) {
            volume::SIMULATED.set(None);
        }
    }

    #[test]
    fn native_slow_setup_preserves_slots_and_revokes_before_delayed_listing() {
        let mut f = Fixture::create("slowsetup");
        let wide = f.write(f.branch(0).join("item-late.bin"), 8192);
        let small = f.write(f.branch(1).join("small.bin"), 4096);
        let root = f.handle();
        let original = mock_volume(12);
        let mut costs = [(Duration::ZERO, Duration::ZERO); 3];
        costs[0] = (Duration::from_millis(108), Duration::from_millis(104));
        for (plan, expected) in [
            (Schedule::ThreeWay, [1, 2, 0]),
            (Schedule::Refresh([true, false, false]), [0, 1, 2]),
        ] {
            let mut session = Session::start(&root, None, &UNINTERRUPTED).unwrap();
            session.first_turns = Schedule::after_discovery(costs);
            let mut order = Vec::new();
            let mut builder = Builder::lab();
            let (rows, hit) = session
                .read_into(plan, |i, _| order.push(i), Some(&mut builder), &mut |_| {})
                .unwrap();
            assert!(!hit);
            assert_eq!(order, expected);
            assert_eq!(rows.map(|r| r.size), [wide, small, 0].map(Size::Complete));
            let snapshot = builder.finish(rows).unwrap();
            assert_eq!(snapshot.folders()[1].direct(), wide);
            assert_eq!(snapshot.folders()[2].direct(), small);
            assert_eq!(session.cached().unwrap(), Some(rows));
            session.finish(()).unwrap();
        }
        let _guard = SimulatedDrive::set(Ok(original));
        let mut session = Session::start(&root, Some(original), &UNINTERRUPTED).unwrap();
        session.first_turns = Schedule::after_discovery(costs);
        LISTING_OPENS.set(0);
        ITEM_OPENS.set(0);
        let mut order = Vec::new();
        let result = session.read(|slot, _| {
            order.push(slot);
            volume::SIMULATED.set(Some(Ok(mock_volume(13))));
        });
        assert_eq!(result, Err("drive changed"));
        assert_eq!(order, [1]);
        assert_eq!((LISTING_OPENS.get(), ITEM_OPENS.get()), (1, 0));
        assert!(session.confirmed.iter().all(Option::is_none));
        assert_eq!(session.cached(), Err("session revoked"));
        println!("LAB_PRIORITY delayed_listing=blocked files=0 cache=revoked refresh=preserved");
    }

    #[test]
    fn native_changed_drive_stops_before_another_result() {
        let f = Fixture::create("drive-change");
        let root = f.handle();
        let original = mock_volume(12);
        let _guard = SimulatedDrive::set(Ok(original));
        let mut delivered = 0;
        let result = cold(&root, Some(original), None, |event| {
            assert!(event.is_some(), "drive changes cannot restart a scan");
            delivered += 1;
            volume::SIMULATED.set(Some(Ok(mock_volume(13))));
        });
        assert!(matches!(result, Err("drive changed")));
        assert_eq!(delivered, 1);
        assert!(matches!(
            Session::start(&root, Some(original), &UNINTERRUPTED),
            Err("drive changed")
        ));
    }

    #[test]
    fn native_changed_drive_blocks_buffered_children_after_a_pause() {
        // Explicit refresh keeps the count rule. A cold start can also
        // suspend a full page of long names before opening the first file.
        for (label, padding, opened, plan) in [
            ("pause", 0, 0, FIXED_ORDER),
            ("pause-long", 60, 32, FIXED_ORDER),
            ("pause-cold", 60, 0, Schedule::ThreeWay),
        ] {
            let mut f = Fixture::create(label);
            for i in 0..48 {
                f.write(
                    f.branch(0)
                        .join(format!("item-{i:02}{}", "x".repeat(padding))),
                    4096,
                );
            }
            let root = f.handle();
            let original = mock_volume(12);
            for last in [1, 2] {
                let _guard = SimulatedDrive::set(Ok(original));
                let mut delivered = Vec::new();
                ITEM_OPENS.set(0);
                let result = cold_with(
                    &root,
                    Some(original),
                    &UNINTERRUPTED,
                    plan,
                    None,
                    &mut |_| {},
                    |event| {
                        let Some((i, _)) = event else {
                            delivered.clear();
                            ITEM_OPENS.set(0);
                            return;
                        };
                        delivered.push(i);
                        if i == last {
                            assert_eq!(ITEM_OPENS.get(), opened);
                            volume::SIMULATED.set(Some(Ok(mock_volume(13))));
                        }
                    },
                );
                assert!(matches!(result, Err("drive changed")));
                assert_eq!(delivered, [1, 2][..last]);
                assert_eq!(ITEM_OPENS.get(), opened);
                println!(
                    "LAB_FS paused before={opened} after={opened} siblings={last} published=false"
                );
            }
        }
    }

    #[test]
    fn native_unverifiable_drive_permanently_revokes_warm_cache() {
        let f = Fixture::create("drive-cache");
        let root = f.handle();
        let original = mock_volume(12);
        let _guard = SimulatedDrive::set(Ok(original));
        let (mut session, rows) = cold(&root, Some(original), None, |_| {}).unwrap();
        assert_eq!(
            session.read(|_, _| panic!("expected cache hit")),
            Ok((rows, true))
        );
        volume::SIMULATED.set(Some(Err("not local")));
        assert_eq!(
            session.read(|_, _| panic!("unexpected scan")),
            Err("not local")
        );
        volume::SIMULATED.set(Some(Ok(original)));
        assert_eq!(
            session.read(|_, _| panic!("unexpected reuse")),
            Err("session revoked")
        );
    }

    #[test]
    fn native_link_names_counted_across_folders_and_refreshed_after_external_write() {
        let mut f = Fixture::create("links");
        let original = f.branch(0).join("item-file.bin");
        let before = f.write(original.clone(), 8192);
        let nested = f.dir(&f.branch(0), "nested");
        let outside = f.root.join("outside.bin");
        for path in [
            nested.join("item-alias.bin"),
            f.branch(1).join("item-other.bin"),
            outside.clone(),
        ] {
            fs::hard_link(&original, &path).unwrap();
            f.files.push(path);
        }
        let mut size = before;
        for pass in 0..2 {
            if pass == 1 {
                let mut writer = OpenOptions::new().append(true).open(&outside).unwrap();
                writer.write_all(&[7; 65536]).unwrap();
                drop(writer);
                size = Fixture::allocation(&outside);
                assert!(size > before);
            }
            let root = f.handle();
            let mut outline = Builder::lab();
            ITEM_OPENS.set(0);
            let mut resets = 0;
            let (mut session, rows) = cold(&root, None, Some(&mut outline), |event| {
                if event.is_none() {
                    resets += 1;
                    ITEM_OPENS.set(0);
                }
            })
            .unwrap();
            assert_eq!(
                rows.map(|r| r.size),
                [size * 2, size, 0].map(Size::Complete)
            );
            assert_eq!(rows.map(|r| r.hard_links), [2, 1, 0]);
            assert_eq!(rows.map(|r| r.skipped), [0; 3]);
            assert_eq!(session.cached().unwrap(), None);
            let snapshot = outline.finish(rows).unwrap();
            assert_eq!(snapshot.folders()[0].files(), 3);
            assert_eq!(snapshot.folders()[0].hard_links(), 3);
            assert_eq!(snapshot.folders()[0].total(), size * 3);
            assert_eq!(snapshot.folders()[1].direct(), size);
            // The first reset may additionally prepare up to three names.
            let opens = ITEM_OPENS.get();
            assert!((3..=if resets == 1 { 6 } else { 3 }).contains(&opens));
            finish_scan(session, rows, Output::CacheProbe).unwrap();
            println!(
                "LAB_LINK pass={pass} allocation={size} counted=3 total={} cache=false resets={resets} opens_after_reset={opens}",
                size * 3
            );
        }
        f.close_and_check();
    }

    #[test]
    fn native_link_retry_checks_only_matching_names_and_discards_all_results() {
        let mut f = Fixture::create("link-retry");
        let original = f.branch(0).join("item-a");
        f.write(original.clone(), 8192);
        let alias = f.branch(2).join("item-b");
        fs::hard_link(&original, &alias).unwrap();
        f.files.push(alias);
        f.write(f.branch(1).join("item-unrelated"), 4096);
        let root = f.handle();
        let session = Session::start(&root, None, &UNINTERRUPTED).unwrap();
        let parent = for_listing(session.confirmed[0].as_ref().unwrap()).unwrap();
        let entry = lookup(&parent, "item-a", false).unwrap();
        drop(parent);
        session.alias_hint.set(Some(entry.id));
        ITEM_OPENS.set(0);
        session.prepare_retry(Instant::now()).unwrap();
        assert_eq!(ITEM_OPENS.get(), 2);
        println!("LAB_LINK discovery=2 unrelated=0");
    }

    #[test]
    fn native_link_rechecks_live_metadata_and_keeps_single_name_strict() {
        let mut f = Fixture::create("link-stamp");
        let original = f.branch(0).join(SAMPLE);
        let external = f.root.join("outside.bin");
        let size = f.write(original.clone(), 8192);
        fs::hard_link(&original, &external).unwrap();
        f.files.push(external.clone());
        let root = f.handle();
        let session = Session::start(&root, None, &UNINTERRUPTED).unwrap();
        let parent = for_listing(session.confirmed[0].as_ref().unwrap()).unwrap();
        let mut listed = lookup(&parent, SAMPLE, false).unwrap();
        listed.allocated = 0;
        listed.logical = 0;
        listed.change = 0;
        let h = open(Some(&parent), SAMPLE, false).unwrap();
        let live = observe(&h, listed, session.volume, false).unwrap();
        let stat =
            (|| -> Check<_> { Ok(info!(h, FileStandardInfo, FILE_STANDARD_INFO)) })().unwrap();
        let verify = |st| file_allocation(&h, listed, live, st, || Ok(()));
        assert_eq!(verify(stat), Ok((size as u64, true)));
        assert_eq!(
            file_allocation(&h, listed, live, stat, || Err("scan cancelled")),
            Err("scan cancelled")
        );
        for links in [0, 1, 3] {
            assert!(
                verify(FILE_STANDARD_INFO {
                    NumberOfLinks: links,
                    ..stat
                })
                .is_err()
            );
        }
        let mut changed = live;
        changed.change = changed.change.wrapping_add(1);
        assert!(file_allocation(&h, listed, changed, stat, || Ok(())).is_err());
        let mut writer = OpenOptions::new().append(true).open(external).unwrap();
        writer.write_all(&[7; 65536]).unwrap();
        drop(writer);
        assert_eq!(verify(stat), Err("file changed"));
        println!(
            "LAB_LINK stale_index=handled changed_handle=blocked invalid_count=blocked cancel=blocked"
        );
    }
}

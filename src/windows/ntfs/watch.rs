//! One-shot change detector. A signal, overflow or error invalidates all results.
//! Never decode filenames and never reset the event during the measurement.
use super::{Check, Owned, reopen};
use folder_meter::records::{Notification, notification};
use windows::Win32::{
    Foundation::*,
    Storage::FileSystem::*,
    System::{IO::*, Threading::*},
};

pub(super) const CHANGED: &str = "tree changed";
pub(super) const MEMBERSHIP: &str = "tree membership changed";

const _: () = {
    assert!(std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileName) == 12);
    assert!(FILE_ACTION_ADDED.0 == 1 && FILE_ACTION_REMOVED.0 == 2);
    assert!(FILE_ACTION_MODIFIED.0 == 3);
    assert!(FILE_ACTION_RENAMED_OLD_NAME.0 == 4 && FILE_ACTION_RENAMED_NEW_NAME.0 == 5);
};

struct Storage {
    io: OVERLAPPED,
    data: [u32; 4096],
}

pub(super) struct Watch {
    directory: Owned,
    event: Owned,
    pending: *mut Storage,
}

impl Watch {
    pub fn start(root: &Owned) -> Check<Self> {
        let filters = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_SIZE
            | FILE_NOTIFY_CHANGE_ATTRIBUTES
            | FILE_NOTIFY_CHANGE_LAST_WRITE
            | FILE_NOTIFY_CHANGE_SECURITY;
        Self::arm(root, filters)
    }

    // Only while discarding a failed scan. No results can be produced under
    // this guard. Stop discovery on membership or security changes.
    pub(super) fn for_discovery(root: &Owned) -> Check<Self> {
        Self::arm(
            root,
            FILE_NOTIFY_CHANGE_FILE_NAME
                | FILE_NOTIFY_CHANGE_DIR_NAME
                | FILE_NOTIFY_CHANGE_SECURITY,
        )
    }

    fn arm(root: &Owned, filters: FILE_NOTIFY_CHANGE) -> Check<Self> {
        let directory = reopen(root, true)?;
        // SAFETY: private manual-reset event. No inheritance or shared name.
        let event =
            Owned(unsafe { CreateEventW(None, true, false, None) }.map_err(|_| "watch event")?);
        let pending = Box::into_raw(Box::new(Storage {
            io: OVERLAPPED {
                hEvent: event.0,
                ..Default::default()
            },
            data: [0; 4096],
        }));
        // SAFETY: the OS owns access to the aligned, stable buffer and OVERLAPPED
        // until completion. Neither is borrowed or moved while I/O is pending.
        unsafe {
            if let Err(e) = ReadDirectoryChangesW(
                directory.0,
                (&raw mut (*pending).data).cast(),
                size_of::<[u32; 4096]>() as u32,
                true,
                filters,
                None,
                Some(&raw mut (*pending).io),
                None,
            ) && e.code() != ERROR_IO_PENDING.to_hresult()
            {
                drop(Box::from_raw(pending));
                return Err("cannot arm watch");
            }
        }
        Ok(Self {
            directory,
            event,
            pending,
        })
    }

    pub fn check(&self) -> Check<()> {
        self.wait(0)
    }

    pub fn wait(&self, millis: u32) -> Check<()> {
        // SAFETY: this object retains exclusive ownership of the event handle.
        match unsafe { WaitForSingleObject(self.event.0, millis) } {
            WAIT_TIMEOUT => Ok(()),
            WAIT_OBJECT_0 => {
                let mut bytes = 0;
                // SAFETY: this one-shot event has signalled completion. No
                // other request is issued on this OVERLAPPED or event.
                unsafe {
                    GetOverlappedResult(
                        self.directory.0,
                        &raw const (*self.pending).io,
                        &mut bytes,
                        false,
                    )
                }
                .map_err(|_| "watch completion failed")?;
                // SAFETY: successful completion above ends kernel access.
                // This one-shot buffer remains owned until Watch is dropped.
                let data = unsafe { &(*self.pending).data };
                match notification(data, bytes as usize) {
                    Ok(Notification::Modified) => Err(CHANGED),
                    Ok(Notification::Membership) => Err(MEMBERSHIP),
                    Err(_) => Err("watch buffer lost"),
                }
            }
            _ => Err("watch event failed"),
        }
    }

    // A final poll alone cannot tell whether a change won the race with
    // cancellation. Only a confirmed cancellation of our request is clean.
    pub(super) fn finish(mut self) -> Check<()> {
        self.close()
    }

    fn close(&mut self) -> Check<()> {
        let pending = std::mem::replace(&mut self.pending, std::ptr::null_mut());
        if pending.is_null() {
            return Ok(());
        }
        // SAFETY: consumed by finish or Drop, never polled again. Wait only
        // on the worker. If the event cannot be confirmed, retain the buffer
        // rather than freeing memory the kernel could still be writing.
        unsafe {
            let io = &raw const (*pending).io;
            let cancelled = CancelIoEx(self.directory.0, Some(io));
            if WaitForSingleObject(self.event.0, INFINITE) != WAIT_OBJECT_0 {
                return Err("watch shutdown failed");
            }
            let mut bytes = 0;
            let completion = GetOverlappedResult(self.directory.0, io, &mut bytes, false);
            drop(Box::from_raw(pending));
            match completion {
                Err(e) if cancelled.is_ok() && e.code() == ERROR_OPERATION_ABORTED.to_hresult() => {
                    Ok(())
                }
                Ok(()) => Err("change at watch shutdown"),
                Err(_) => Err("watch shutdown failed"),
            }
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

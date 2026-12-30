//! One-shot change detector. A signal, overflow or error invalidates all results.
//! Never decode filenames and never reset the event during the measurement.
use super::{Check, Owned, reopen};
use windows::Win32::{
    Foundation::*,
    Storage::FileSystem::*,
    System::{IO::*, Threading::*},
};

pub(super) const CHANGED: &str = "tree changed";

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
        let filters = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_SIZE
            | FILE_NOTIFY_CHANGE_ATTRIBUTES
            | FILE_NOTIFY_CHANGE_LAST_WRITE
            | FILE_NOTIFY_CHANGE_SECURITY;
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
                if !(12..=16384).contains(&bytes) {
                    return Err("watch buffer lost");
                }
                #[cfg(test)]
                {
                    // Only inspect the fixed header in the temporary test tree.
                    let action = unsafe { (*self.pending).data[1] };
                    eprintln!("LAB_NOTIFY bytes={bytes} action={action}");
                }
                Err(CHANGED)
            }
            _ => Err("watch event failed"),
        }
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: cancellation may race with completion. Wait only on the worker.
        // Never free kernel-visible storage until its event has been signaled.
        unsafe {
            let _ = CancelIoEx(self.directory.0, Some(&raw const (*self.pending).io));
            if WaitForSingleObject(self.event.0, INFINITE) == WAIT_OBJECT_0 {
                drop(Box::from_raw(self.pending));
            }
        }
    }
}

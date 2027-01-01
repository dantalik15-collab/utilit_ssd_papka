//! CI only. Observe the minifilters on the verified checkout volume.
//! No loading, attaching, provider calls or logging other filter names.
use super::*;
use windows::Win32::Storage::InstallableFileSystems::*;
use windows::core::{HRESULT, PCWSTR};

#[repr(C)]
struct Record {
    info: INSTANCE_FULL_INFORMATION,
    body: [u16; 2048],
}
impl Record {
    fn new() -> Self {
        Self {
            info: INSTANCE_FULL_INFORMATION::default(),
            body: [0; 2048],
        }
    }

    fn is_cloud(&self, returned: usize) -> Option<bool> {
        let start = usize::from(self.info.FilterNameBufferOffset);
        let length = usize::from(self.info.FilterNameLength);
        let end = start + length;
        let base = std::mem::offset_of!(Self, body);
        if returned > size_of::<Self>()
            || end > returned
            || start < base
            || self.info.NextEntryOffset != 0
            || length == 0
            || !start.is_multiple_of(2)
            || !length.is_multiple_of(2)
        {
            return None;
        }
        let name = self.body.get((start - base) / 2..(end - base) / 2)?;
        if name.contains(&0) {
            return None;
        }
        Some(
            name.len() == 6
                && name.iter().zip(b"cldflt").all(|(&unit, &expected)| {
                    u8::try_from(unit).is_ok_and(|c| c.to_ascii_lowercase() == expected)
                }),
        )
    }
}

struct Search(HANDLE);
impl Drop for Search {
    fn drop(&mut self) {
        // SAFETY: only constructed for a successful FindFirst. This is the
        // volume-instance search handle, not a file or driver handle.
        unsafe {
            let _ = FilterVolumeInstanceFindClose(self.0);
        }
    }
}

fn enumerate(target: Volume) -> Result<bool, HRESULT> {
    let name: Vec<_> = target.to_string().encode_utf16().chain([0]).collect();
    let mut record = Record::new();
    let mut count = 0;
    let mut handle = HANDLE::default();
    let capacity = size_of::<Record>() as u32;
    // SAFETY: the name is a validated, terminated NT volume name. The
    // output is an aligned block of integers, with its exact byte capacity.
    let first = unsafe {
        FilterVolumeInstanceFindFirst(
            PCWSTR(name.as_ptr()),
            InstanceFullInformation,
            (&raw mut record).cast(),
            capacity,
            &mut count,
            &mut handle,
        )
    };
    if let Err(e) = first {
        return if e.code() == ERROR_NO_MORE_ITEMS.to_hresult() {
            Ok(false)
        } else {
            Err(e.code())
        };
    }
    if handle.is_invalid() {
        return Err(E_HANDLE);
    }
    let search = Search(handle);
    for index in 0..64 {
        if record.is_cloud(count as usize).ok_or(E_UNEXPECTED)? {
            return Ok(true);
        }
        if index == 63 {
            break;
        }
        record = Record::new();
        count = 0;
        // SAFETY: search lives through the call. Same output layout as above.
        let next = unsafe {
            FilterVolumeInstanceFindNext(
                search.0,
                InstanceFullInformation,
                (&raw mut record).cast(),
                capacity,
                &mut count,
            )
        };
        if let Err(e) = next {
            return if e.code() == ERROR_NO_MORE_ITEMS.to_hresult() {
                Ok(false)
            } else {
                Err(e.code())
            };
        }
    }
    Err(ERROR_MORE_DATA.to_hresult())
}

pub(super) fn observe(fixture: &Owned) -> Check<()> {
    let (target, root) = lab_root()?;
    if identify(fixture, true)?.VolumeSerialNumber != identify(&root, true)?.VolumeSerialNumber {
        return Err("wrong fixture volume");
    }
    let status = enumerate(target);
    volume::verify(target)?;
    match status {
        Ok(true) => println!("LAB_CLOUD volume_filter=attached"),
        Ok(false) => println!("LAB_CLOUD volume_filter=not_listed"),
        Err(hr) => println!("LAB_CLOUD volume_filter=unknown hr=0x{:08X}", hr.0),
    }
    Ok(())
}

#[test]
fn filter_name_is_counted_in_bytes_and_never_guessed() {
    let mut r = Record::new();
    let base = std::mem::offset_of!(Record, body);
    let len = base + 14;
    r.info.FilterNameBufferOffset = (base + 2) as u16;
    r.info.FilterNameLength = 12;
    r.body[1..7].copy_from_slice(&"CLdFlt".encode_utf16().collect::<Vec<_>>());
    assert_eq!(r.is_cloud(len), Some(true));
    for n in 0..len {
        assert_eq!(r.is_cloud(n), None);
    }
    assert_eq!(r.is_cloud(size_of::<Record>() + 1), None);
    r.body[7] = 88;
    assert_eq!(r.is_cloud(len + 2), Some(true));
    r.info.FilterNameLength = 14;
    assert_eq!(r.is_cloud(len + 2), Some(false));
    r.info.FilterNameLength = 11;
    assert_eq!(r.is_cloud(len), None);
    r.info.FilterNameLength = 12;
    for offset in [0, 1, base as u16 - 2, base as u16 + 1, u16::MAX] {
        r.info.FilterNameBufferOffset = offset;
        assert_eq!(r.is_cloud(len), None);
    }
    r.info.FilterNameBufferOffset = (base + 2) as u16;
    r.info.NextEntryOffset = 4;
    assert_eq!(r.is_cloud(len), None);
    r.info.NextEntryOffset = 0;
    r.body[1] = 0;
    assert_eq!(r.is_cloud(len), None);
}

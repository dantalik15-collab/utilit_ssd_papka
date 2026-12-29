use crate::common::{Check, Owned};
use folder_meter::records::{self, Entry};
use windows::{
    Wdk::{Foundation::OBJECT_ATTRIBUTES, Storage::FileSystem as nt},
    Win32::{Foundation::*, Storage::FileSystem::*, System::IO::IO_STATUS_BLOCK},
    core::{PWSTR, w},
};

const _: () = {
    assert!(std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, FileName) == records::NAME);
    assert!(std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, FileAttributes) == records::ATTR);
    assert!(std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, FileId) == records::ID);
};
const LAB: &str = "FolderMeterLab";
const SAMPLE: &str = "sample.bin";

fn device() -> Check<String> {
    let mut buf = [0u16; 512];
    // SAFETY: literal terminated device name and writable output buffer.
    let len = unsafe { QueryDosDeviceW(w!("D:"), Some(&mut buf)) } as usize;
    let first = buf
        .get(..len)
        .and_then(|b| b.split(|x| *x == 0).next())
        .ok_or("device")?;
    let path = String::from_utf16(first).map_err(|_| "device encoding")?;
    let digits = path
        .strip_prefix(r"\Device\HarddiskVolume")
        .ok_or("not local")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err("unknown volume");
    }
    // Check the already classified target, not a second resolution of D:.
    let root: Vec<_> = format!("\\\\?\\GLOBALROOT{path}\\\0")
        .encode_utf16()
        .collect();
    // SAFETY: the target contains only the validated device prefix and digits.
    if unsafe { GetDriveTypeW(windows::core::PCWSTR(root.as_ptr())) } != 3 {
        return Err("not fixed");
    }
    Ok(path)
}

fn open(parent: Option<&Owned>, name: &str, directory: bool) -> Check<Owned> {
    if parent.is_some() && !matches!((name, directory), (LAB, true) | (SAMPLE, false)) {
        return Err("unexpected component");
    }
    let mut chars: Vec<_> = name.encode_utf16().collect();
    let len = u16::try_from(chars.len() * 2).map_err(|_| "length")?;
    let string = UNICODE_STRING {
        Length: len,
        MaximumLength: len,
        Buffer: PWSTR(chars.as_mut_ptr()),
    };
    let obj = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.map_or(HANDLE::default(), |p| p.0),
        ObjectName: &string,
        Attributes: OBJ_DONT_REPARSE,
        ..Default::default()
    };
    let mut handle = HANDLE::default();
    let mut status = IO_STATUS_BLOCK::default();
    let mut access = FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    let kind = if directory {
        access |= FILE_LIST_DIRECTORY;
        nt::FILE_DIRECTORY_FILE
    } else {
        nt::FILE_NON_DIRECTORY_FILE
    };
    let flags = kind
        | nt::FILE_OPEN_NO_RECALL
        | nt::FILE_OPEN_REPARSE_POINT
        | nt::FILE_SYNCHRONOUS_IO_NONALERT;
    // SAFETY: all descriptors, name and parent live until synchronous return.
    // No retry with weaker options if the combination is not supported.
    let code = unsafe {
        nt::NtCreateFile(
            &mut handle,
            access,
            &obj,
            &mut status,
            None,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            nt::FILE_OPEN,
            flags,
            None,
            0,
        )
    };
    eprintln!(
        "dir={directory} access={:#x} flags={:#x} NTSTATUS={:#010x}",
        access.0, flags.0, code.0
    );
    if code.0 < 0 || handle.is_invalid() {
        return Err("NtCreateFile");
    }
    let owned = Owned(handle);
    if code.0 != 0 || status.Information != 1 {
        return Err("unexpected open result");
    }
    Ok(owned)
}

// All queries below are fixed-size POD output structures from windows-rs.
macro_rules! info {
    ($handle:expr,$class:ident,$ty:ty) => {{
        let mut data = <$ty>::default();
        let h = $handle.0;
        // SAFETY: each call pairs its class with the corresponding structure.
        unsafe {
            GetFileInformationByHandleEx(h, $class, (&raw mut data).cast(), size_of::<$ty>() as u32)
        }
        .map_err(|_| stringify!($class))?;
        data
    }};
}
fn identify(h: &Owned, dir: bool) -> Check<FILE_ID_INFO> {
    let attrs = info!(h, FileAttributeTagInfo, FILE_ATTRIBUTE_TAG_INFO);
    let id = info!(h, FileIdInfo, FILE_ID_INFO);
    let e = Entry {
        id: id.FileId.Identifier,
        attrs: attrs.FileAttributes,
    };
    if !e.allowed(dir) || attrs.ReparseTag != 0 {
        return Err("unsupported attributes");
    }
    Ok(id)
}

#[repr(align(8))]
struct Page([u8; 16384]);

fn lookup(parent: &Owned, name: &str, dir: bool) -> Check<Entry> {
    let expected: Vec<_> = name.encode_utf16().collect();
    let mut page = Page([0; 16384]);
    let mut class = FileIdExtdDirectoryRestartInfo;
    // A hard cap limits accidental work on a non-lab volume.
    for _ in 0..4 {
        page.0.fill(0);
        // SAFETY: aligned, initialized, bounded, and parsed only on success.
        unsafe {
            GetFileInformationByHandleEx(
                parent.0,
                class,
                page.0.as_mut_ptr().cast(),
                page.0.len() as u32,
            )
        }
        .map_err(|_| "entry missing or enumeration failed")?;
        if let Some(e) = records::find(&page.0, &expected).map_err(|_| "invalid directory data")? {
            if !e.allowed(dir) {
                return Err("excluded before open");
            }
            return Ok(e);
        }
        class = FileIdExtdDirectoryInfo;
    }
    Err("enumeration budget")
}
fn verify(
    parent: &Owned,
    h: &Owned,
    name: &str,
    dir: bool,
    volume: u64,
    entry: Entry,
) -> Check<()> {
    let id = identify(h, dir)?;
    if id.VolumeSerialNumber != volume
        || id.FileId.Identifier != entry.id
        || lookup(parent, name, dir)? != entry
    {
        return Err("object changed");
    }
    Ok(())
}

pub fn sample() -> Check<u64> {
    let target = device()?;
    let root = open(None, &format!("{target}\\"), true)?;
    let mut fs = [0u16; 32];
    // SAFETY: live root handle and writable UTF-16 output.
    unsafe { GetVolumeInformationByHandleW(root.0, None, None, None, None, Some(&mut fs)) }
        .map_err(|_| "filesystem")?;
    if fs[..5] != [78, 84, 70, 83, 0] {
        return Err("NTFS required");
    }
    let vol = identify(&root, true)?.VolumeSerialNumber;
    let lab = lookup(&root, LAB, true)?;
    let folder = open(Some(&root), LAB, true)?;
    verify(&root, &folder, LAB, true, vol, lab)?;
    let file = lookup(&folder, SAMPLE, false)?;
    verify(&root, &folder, LAB, true, vol, lab)?;
    let h = open(Some(&folder), SAMPLE, false)?;
    verify(&folder, &h, SAMPLE, false, vol, file)?;
    let stat = info!(h, FileStandardInfo, FILE_STANDARD_INFO);
    if stat.DeletePending != 0 || stat.Directory != 0 || stat.NumberOfLinks != 1 {
        return Err("not a stable single file");
    }
    verify(&folder, &h, SAMPLE, false, vol, file)?;
    verify(&root, &folder, LAB, true, vol, lab)?;
    if device()? != target {
        return Err("drive changed");
    }
    u64::try_from(stat.AllocationSize).map_err(|_| "invalid size")
}

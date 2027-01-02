use crate::common::{Check, Owned};
use crate::volume::{self, Volume, device};
use folder_meter::records::{self, Entry};
use windows::{
    Wdk::{Foundation::OBJECT_ATTRIBUTES, Storage::FileSystem as nt},
    Win32::{Foundation::*, Storage::FileSystem::*, System::IO::IO_STATUS_BLOCK},
    core::PWSTR,
};

const _: () = {
    assert!(std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, ChangeTime) == records::CHANGE);
    assert!(std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, EndOfFile) == records::EOF);
    assert!(std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, AllocationSize) == records::ALLOC);
    assert!(std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, ReparsePointTag) == records::TAG);
    assert!(std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, FileName) == records::NAME);
    assert!(std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, FileAttributes) == records::ATTR);
    assert!(std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, FileId) == records::ID);
};
const DENIED: &str = "access denied";
const LAB: &str = "FolderMeterLab";
const SAMPLE: &str = "sample.bin";

// Fixed lab names and the validated volume root fit in the native-open
// buffer. Never truncate UTF-16 or allocate per root recheck.
fn wide_name<'a>(name: &str, buf: &'a mut [u16; 256]) -> Check<&'a [u16]> {
    let mut len = 0;
    for unit in name.encode_utf16() {
        *buf.get_mut(len).ok_or("length")? = unit;
        len += 1;
    }
    Ok(&buf[..len])
}

fn open(parent: Option<&Owned>, name: &str, directory: bool) -> Check<Owned> {
    if parent.is_some() && !matches!((name, directory), (LAB, true) | (SAMPLE, false)) {
        return Err("unexpected component");
    }
    let mut buf = [0; 256];
    let name = wide_name(name, &mut buf)?;
    native_open(Request::Metadata {
        parent,
        name,
        directory,
    })
}

#[cfg(test)]
thread_local! {
    static METADATA_READS: std::cell::Cell<u64> = const {std::cell::Cell::new(0)};
    static LISTING_OPENS: std::cell::Cell<u32> = const {std::cell::Cell::new(0)};
    static PINNED_OPENS: std::cell::Cell<[u32;2]> = const {std::cell::Cell::new([0;2])};
    static EXCLUDED_OPENS: std::cell::Cell<u32> = const {std::cell::Cell::new(0)};
    static ITEM_OPENS: std::cell::Cell<u32> = const {std::cell::Cell::new(0)};
}

enum Request<'a> {
    Metadata {
        parent: Option<&'a Owned>,
        name: &'a [u16],
        directory: bool,
    },
    Listing(&'a Owned),
    Watch(&'a Owned),
}

fn native_open(request: Request<'_>) -> Check<Owned> {
    #[cfg(test)]
    if let Request::Metadata {
        name,
        directory: true,
        ..
    } = &request
    {
        let mut counts = PINNED_OPENS.get();
        if name.iter().copied().eq(LAB.encode_utf16()) {
            counts[0] += 1;
        } else if name
            .iter()
            .copied()
            .eq(folder_meter::binding::NAMES[0].encode_utf16())
        {
            counts[1] += 1;
        }
        PINNED_OPENS.set(counts);
    }
    #[cfg(test)]
    if let Request::Metadata { name, .. } = &request
        && name.iter().copied().eq("redirect".encode_utf16())
    {
        EXCLUDED_OPENS.set(EXCLUDED_OPENS.get() + 1);
    }
    #[cfg(test)]
    if let Request::Metadata { name, .. } = &request
        && name.starts_with(&[105, 116, 101, 109, 45])
    // item-
    {
        ITEM_OPENS.set(ITEM_OPENS.get() + 1);
    }
    #[cfg(test)]
    if matches!(request, Request::Listing(_)) {
        LISTING_OPENS.set(LISTING_OPENS.get() + 1);
    }
    let asynchronous = matches!(request, Request::Watch(_));
    let base = FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    let (parent, name, directory, access) = match request {
        Request::Metadata {
            parent,
            name,
            directory,
        } => {
            if parent.is_some() && !records::component(name) {
                return Err("invalid child name");
            }
            (parent, name, directory, base)
        }
        // An empty relative name reopens the object of the live directory
        // handle. Never pass a caller-controlled child name with LIST_DIRECTORY.
        Request::Listing(dir) | Request::Watch(dir) => {
            (Some(dir), &[][..], true, base | FILE_LIST_DIRECTORY)
        }
    };
    let mut chars = [0u16; 256];
    chars
        .get_mut(..name.len())
        .ok_or("length")?
        .copy_from_slice(name);
    let len = (name.len() * 2) as u16;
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
    // By name, never request the overlapping LIST_DIRECTORY/READ_DATA bit.
    // DIRECTORY_FILE + both anti-recall/reparse guards can yield INVALID_PARAMETER.

    let kind = if directory {
        nt::NTCREATEFILE_CREATE_OPTIONS(0)
    } else {
        nt::FILE_NON_DIRECTORY_FILE
    };
    let mut flags = kind | nt::FILE_OPEN_NO_RECALL | nt::FILE_OPEN_REPARSE_POINT;
    if !asynchronous {
        flags |= nt::FILE_SYNCHRONOUS_IO_NONALERT;
    }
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
    if code == STATUS_ACCESS_DENIED {
        return Err(DENIED);
    }
    if code.0 != 0 {
        eprintln!(
            "dir={directory} access={:#x} flags={:#x} NTSTATUS={:#010x}",
            access.0, flags.0, code.0
        );
    }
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
        #[cfg(test)]
        METADATA_READS.set(METADATA_READS.get() + 1);
        // SAFETY: each call pairs its class with the corresponding structure.
        unsafe {
            GetFileInformationByHandleEx(h, $class, (&raw mut data).cast(), size_of::<$ty>() as u32)
        }
        .map_err(|e| {
            if e.code() == E_ACCESSDENIED {
                DENIED
            } else {
                stringify!($class)
            }
        })?;
        data
    }};
}
#[path = "ntfs/cloud.rs"]
pub mod cloud;
#[cfg(test)]
#[path = "ntfs/filter.rs"]
mod filter;
#[path = "ntfs/load.rs"]
mod load;
#[path = "ntfs/tree.rs"]
pub mod tree;
#[path = "ntfs/watch.rs"]
mod watch;

fn identify(h: &Owned, dir: bool) -> Check<FILE_ID_INFO> {
    let attrs = info!(h, FileAttributeTagInfo, FILE_ATTRIBUTE_TAG_INFO);
    let id = info!(h, FileIdInfo, FILE_ID_INFO);
    if !records::allowed_object(
        attrs.FileAttributes,
        attrs.ReparseTag,
        id.FileId.Identifier,
        dir,
    ) {
        return Err("unsupported attributes");
    }
    Ok(id)
}

/// A live, verified directory object cannot turn into a regular file. Do not
/// resolve its name again when requesting the overlapping listing right.
fn for_listing(meta: &Owned) -> Check<Owned> {
    reopen(meta, false)
}
fn reopen(meta: &Owned, watch: bool) -> Check<Owned> {
    let before = identify(meta, true)?;
    let stat = info!(meta, FileStandardInfo, FILE_STANDARD_INFO);
    if stat.Directory == 0 || stat.DeletePending != 0 {
        return Err("not a live directory");
    }
    let h = native_open(if watch {
        Request::Watch(meta)
    } else {
        Request::Listing(meta)
    })?;
    if identify(&h, true)? != before || identify(meta, true)? != before {
        return Err("directory identity changed");
    }
    Ok(h)
}

#[repr(align(8))]
struct Page([u8; 16384]);

fn lookup(parent: &Owned, name: &str, dir: bool) -> Check<Entry> {
    let mut buf = [0; 256];
    let expected = wide_name(name, &mut buf)?;
    let mut page = Page([0; 16384]);
    let mut class = FileIdExtdDirectoryRestartInfo;
    // A hard cap limits accidental work on a non-lab volume.
    for index in 0..4 {
        if index != 0 {
            page.0.fill(0);
        }
        // SAFETY: aligned, initialized, bounded, and parsed only on success.
        unsafe {
            GetFileInformationByHandleEx(
                parent.0,
                class,
                page.0.as_mut_ptr().cast(),
                page.0.len() as u32,
            )
        }
        .map_err(|e| {
            if e.code() == E_ACCESSDENIED {
                DENIED
            } else {
                "entry missing or enumeration failed"
            }
        })?;
        if let Some(e) = records::find(&page.0, expected).map_err(|_| "invalid directory data")? {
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
    mut entry: Entry,
) -> Check<Entry> {
    let id = identify(h, dir)?;
    if id.VolumeSerialNumber != volume || id.FileId.Identifier != entry.id {
        return Err("object identity changed");
    }
    let current = lookup(parent, name, dir)?;
    // A directory's parent index is an identity check, not a clock. Sample
    // change times on the live handles and compare like with like.
    if dir {
        if entry.id != current.id || entry.attrs != current.attrs || entry.tag != current.tag {
            return Err("directory membership changed");
        }
        let basic = info!(h, FileBasicInfo, FILE_BASIC_INFO);
        if basic.FileAttributes != current.attrs {
            return Err("directory attributes changed");
        }
        entry.change = basic.ChangeTime;
    } else if current != entry {
        return Err("file entry changed");
    }
    Ok(entry)
}

fn lab_root() -> Check<(Volume, Owned)> {
    checked_lab_root(|| Ok(()))
}
fn checked_lab_root(checkpoint: impl Fn() -> Check<()>) -> Check<(Volume, Owned)> {
    let target = device()?;
    checkpoint()?;
    let root = open(None, &format!("{target}\\"), true)?;
    checkpoint()?;
    let mut fs = [0u16; 32];
    // SAFETY: live root handle and writable UTF-16 output.
    unsafe { GetVolumeInformationByHandleW(root.0, None, None, None, None, Some(&mut fs)) }
        .map_err(|_| "filesystem")?;
    if fs[..5] != [78, 84, 70, 83, 0] {
        return Err("NTFS required");
    }
    checkpoint()?;
    let listing = for_listing(&root)?;
    checkpoint()?;
    volume::verify(target)?;
    checkpoint()?;
    Ok((target, listing))
}
pub fn sample() -> Check<u64> {
    let (target, listing) = lab_root()?;
    let bytes = measure_lab(&listing)?;
    volume::verify(target)?;
    Ok(bytes)
}
fn measure_lab(root: &Owned) -> Check<u64> {
    let vol = identify(root, true)?.VolumeSerialNumber;
    let lab = lookup(root, LAB, true)?;
    let metadata = open(Some(root), LAB, true)?;
    verify(root, &metadata, LAB, true, vol, lab)?;
    let folder = for_listing(&metadata)?;
    verify(root, &folder, LAB, true, vol, lab)?;
    let file = lookup(&folder, SAMPLE, false)?;
    verify(root, &folder, LAB, true, vol, lab)?;
    let h = open(Some(&folder), SAMPLE, false)?;
    verify(&folder, &h, SAMPLE, false, vol, file)?;
    let basic = info!(h, FileBasicInfo, FILE_BASIC_INFO);
    let stat = info!(h, FileStandardInfo, FILE_STANDARD_INFO);
    if !file.matches_file(basic.ChangeTime, stat.EndOfFile, stat.AllocationSize) {
        return Err("file changed before measurement");
    }
    if stat.DeletePending != 0 || stat.Directory != 0 || stat.NumberOfLinks != 1 {
        return Err("not a stable single file");
    }
    verify(&folder, &h, SAMPLE, false, vol, file)?;
    verify(root, &folder, LAB, true, vol, lab)?;
    let current = info!(h, FileStandardInfo, FILE_STANDARD_INFO);
    let end = info!(h, FileBasicInfo, FILE_BASIC_INFO);
    if current != stat
        || end.ChangeTime != basic.ChangeTime
        || end.FileAttributes != basic.FileAttributes
    {
        return Err("file changed during measurement");
    }
    u64::try_from(stat.AllocationSize).map_err(|_| "invalid size")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};
    #[test]
    fn native_fixed_buffer_rejects_split_surrogates_without_truncating() {
        let mut buf = [0; 256];
        let exact = format!("{}📁", "x".repeat(254));
        assert_eq!(
            wide_name(&exact, &mut buf).unwrap(),
            exact.encode_utf16().collect::<Vec<_>>()
        );
        assert_eq!(wide_name(&format!("x{exact}"), &mut buf), Err("length"));
        assert_eq!(wide_name("D", &mut buf).unwrap(), &[68]);
    }

    #[test]
    fn native_hosted_runner_volume_metadata() {
        // CI only. Open the root of the runner's checkout drive for metadata.
        // Do not list entries, create a lab directory or accept a custom path.
        if std::env::var("FOLDER_METER_CHECK_RUNNER_VOLUME").as_deref() != Ok("1") {
            return;
        }
        assert!(env!("CARGO_MANIFEST_DIR").starts_with(r"D:\"));
        let (target, root) = lab_root().expect("runner volume check");
        assert_eq!(device().unwrap(), target);
        identify(&root, true).unwrap();
        println!("LAB_VOLUME root verified");
    }
    #[test]
    fn native_relative_open_on_checkout_fixture() {
        // Only the checkout fixture. Does not use D:, Explorer or a user-supplied path.
        let root = OpenOptions::new()
            .access_mode((FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE).0)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
            .custom_flags(
                (FILE_FLAG_BACKUP_SEMANTICS
                    | FILE_FLAG_OPEN_REPARSE_POINT
                    | FILE_FLAG_OPEN_NO_RECALL)
                    .0,
            )
            .open(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/lab"))
            .unwrap();
        use std::os::windows::io::IntoRawHandle;
        let root = Owned(HANDLE(root.into_raw_handle()));
        cloud::fixture(&root);
        let bytes = measure_lab(&root).expect("native test fixture was rejected");
        let entry = lookup(&root, LAB, true).unwrap();
        let meta = open(Some(&root), LAB, true).unwrap();
        let lab = for_listing(&meta).unwrap();
        assert_eq!(identify(&lab, true).unwrap().FileId.Identifier, entry.id);
        let sample = lookup(&lab, SAMPLE, false).unwrap();
        assert_eq!(bytes, sample.allocated as u64);
        let ordinary = open(Some(&lab), SAMPLE, false).unwrap();
        assert!(for_listing(&ordinary).is_err());
        assert!(lookup(&lab, SAMPLE, true).is_err());
        assert!(open(Some(&lab), "wrong.bin", false).is_err());
        assert!(open(Some(&lab), SAMPLE, true).is_err());
    }
}

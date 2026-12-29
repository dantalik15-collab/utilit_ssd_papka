use crate::common::Check;
use windows::{
    Win32::Storage::FileSystem::{GetDriveTypeW, QueryDosDeviceW},
    core::w,
};

pub fn device() -> Check<String> {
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

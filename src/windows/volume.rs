use crate::common::Check;
pub use folder_meter::source::Volume;
use windows::{
    Win32::Storage::FileSystem::{GetDriveTypeW, QueryDosDeviceW},
    core::w,
};

// Tests can simulate a changed or missing letter without touching DOS devices.
#[cfg(test)]
thread_local! {
    pub(crate) static SIMULATED: std::cell::Cell<Option<Check<Volume>>> = const { std::cell::Cell::new(None) };
}

fn mapping() -> Check<Volume> {
    #[cfg(test)]
    if let Some(reply) = SIMULATED.get() {
        return reply;
    }
    let mut buf = [0u16; 512];
    // SAFETY: literal terminated device name and writable output buffer.
    let len = unsafe { QueryDosDeviceW(w!("D:"), Some(&mut buf)) } as usize;
    if len == 0 {
        return Err("device");
    }
    Volume::parse(buf.get(..len).ok_or("device")?).ok_or("not local")
}

/// No allocation and no path access, including on mismatch.
pub fn verify(expected: Volume) -> Check<()> {
    if mapping()? != expected {
        return Err("drive changed");
    }
    Ok(())
}

pub fn device() -> Check<Volume> {
    let path = mapping()?;
    // Check the already classified target, not a second resolution of D:.
    let root: Vec<_> = format!("\\\\?\\GLOBALROOT{path}\\\0")
        .encode_utf16()
        .collect();
    // SAFETY: the target contains only the validated device prefix and digits.
    if unsafe { GetDriveTypeW(windows::core::PCWSTR(root.as_ptr())) } != 3 {
        return Err("not fixed");
    }
    verify(path)?;
    Ok(path)
}

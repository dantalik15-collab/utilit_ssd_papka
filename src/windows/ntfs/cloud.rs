//! Separate metadata diagnostic. No outcome authorizes a scan.
use super::*;
use folder_meter::binding::NAMES;
use windows::Win32::Storage::CloudFilters::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    NoRoot,
    SyncRoot(&'static str),
    Unknown(&'static str, i32),
}

fn classify(name: &'static str, status: windows::core::Result<()>) -> Outcome {
    match status {
        Ok(()) => Outcome::SyncRoot(name),
        Err(e) if e.code() == ERROR_NOT_A_CLOUD_SYNC_ROOT.to_hresult() => Outcome::NoRoot,
        Err(e) => Outcome::Unknown(name, e.code().0),
    }
}

fn query(directory: &Owned) -> windows::core::Result<()> {
    let mut basic = CF_SYNC_ROOT_BASIC_INFO::default();
    // SAFETY: a live directory handle with READ_ATTRIBUTES. BASIC requires
    // exactly this structure. The output is never used, even on success.
    unsafe {
        CfGetSyncRootInfoByHandle(
            directory.0,
            CF_SYNC_ROOT_INFO_BASIC,
            (&raw mut basic).cast(),
            size_of_val(&basic) as u32,
            None,
        )
    }
}

pub fn diagnose(branches: bool) -> Check<Outcome> {
    let (target, root) = lab_root()?;
    probe(&root, Some(target), branches, query)
}

// Only the three fixed branches, one level deep. Never ask for listing
// rights on a branch. Keep each checked object pinned until the final check.
pub(super) fn probe(
    root: &Owned,
    target: Option<Volume>,
    branches: bool,
    mut ask: impl FnMut(&Owned) -> windows::core::Result<()>,
) -> Check<Outcome> {
    let vol = identify(root, true)?.VolumeSerialNumber;
    let lab = lookup(root, LAB, true)?;
    let meta = open(Some(root), LAB, true)?;
    let verify_lab = || {
        if let Some(target) = target {
            volume::verify(target)?;
        }
        verify(root, &meta, LAB, true, vol, lab)
    };
    verify_lab()?;
    // A previous NoRoot can expire without a change of file ID. Stop on
    // the first ambiguous response, even if it is the very last check.
    let mut check = |name, directory: &Owned| -> Check<Outcome> {
        let result = classify(name, ask(directory));
        if result == Outcome::NoRoot {
            verify_lab()?;
        }
        Ok(result)
    };
    let result = check(LAB, &meta)?;
    if result != Outcome::NoRoot {
        return Ok(result);
    }
    if !branches {
        return check(LAB, &meta);
    }

    let parent = for_listing(&meta)?;
    let mut held = [const { None }; NAMES.len()];
    for (slot, name) in NAMES.into_iter().enumerate() {
        verify_lab()?;
        let (entry, child) = tree::discover(&parent, slot, vol, None, || Ok(()))?;
        verify_lab()?;
        for (label, handle) in [(name, &child), (LAB, &meta)] {
            let result = check(label, handle)?;
            if result != Outcome::NoRoot {
                return Ok(result);
            }
        }
        verify(&parent, &child, name, true, vol, entry)?;
        held[slot] = Some((entry, child));
    }
    // Replay the fixed set on the original handles. Validate membership
    // again after the last callback in case an earlier branch was replaced.
    for (name, checked) in NAMES.into_iter().zip(&held) {
        let (entry, child) = checked.as_ref().ok_or("missing branch")?;
        verify(&parent, child, name, true, vol, *entry)?;
        let result = check(name, child)?;
        if result != Outcome::NoRoot {
            return Ok(result);
        }
    }
    let result = check(LAB, &meta)?;
    if result != Outcome::NoRoot {
        return Ok(result);
    }
    for (name, checked) in NAMES.into_iter().zip(&held) {
        let (entry, child) = checked.as_ref().ok_or("missing branch")?;
        verify(&parent, child, name, true, vol, *entry)?;
    }
    verify_lab()?;
    Ok(Outcome::NoRoot)
}

#[cfg(test)]
fn filter_state() -> windows::core::Result<&'static str> {
    use windows::Win32::System::Services::*;
    use windows::core::{Owned as ServiceHandle, w};
    // SAFETY: local default manager, fixed service, query-only access.
    // The two newly returned handles have unique owners on all exit paths.
    unsafe {
        let manager = ServiceHandle::new(OpenSCManagerW(None, None, SC_MANAGER_CONNECT)?);
        let filter =
            ServiceHandle::new(OpenServiceW(*manager, w!("CldFlt"), SERVICE_QUERY_STATUS)?);
        let mut status = SERVICE_STATUS::default();
        QueryServiceStatus(*filter, &mut status)?;
        Ok(match status.dwCurrentState {
            SERVICE_RUNNING => "running",
            SERVICE_STOPPED => "stopped",
            _ => "other",
        })
    }
}

#[cfg(test)]
pub(super) fn fixture(root: &Owned) {
    // SAFETY: no inputs. Version availability is not a verdict on this volume.
    let platform = unsafe { CfGetPlatformInfo() }.map_err(|e| e.code());
    println!("LAB_PLATFORM {platform:?}");
    if std::env::var("FOLDER_METER_CHECK_RUNNER_VOLUME").as_deref() == Ok("1") {
        filter::observe(root).expect("checkout volume changed");
        // Observational only. A running filter need not be attached here.
        match filter_state() {
            Ok(state) => println!("LAB_CLOUD CldFlt={state}"),
            Err(e) if e.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => {
                println!("LAB_CLOUD CldFlt=absent")
            }
            Err(e) => println!("LAB_CLOUD CldFlt=unknown hr=0x{:08X}", e.code().0),
        }
    }
    let result = probe(root, None, false, query);
    println!("LAB_SYNC fixture {result:?}");
    if let Ok(Outcome::Unknown(_, hr)) = result {
        println!("Cloud Files HRESULT 0x{hr:08X}");
    }
}

#[test]
fn sync_root_and_inconclusive_results_block_listing() {
    assert_eq!(classify(LAB, Ok(())), Outcome::SyncRoot(LAB));
    assert_eq!(
        classify(LAB, Err(ERROR_NOT_A_CLOUD_SYNC_ROOT.to_hresult().into())),
        Outcome::NoRoot
    );
    for error in [
        ERROR_INVALID_FUNCTION,
        ERROR_NOT_A_CLOUD_FILE,
        ERROR_ACCESS_DENIED,
        ERROR_INVALID_PARAMETER,
        ERROR_NOT_SUPPORTED,
        ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING,
    ] {
        let hr = error.to_hresult();
        assert_eq!(classify(LAB, Err(hr.into())), Outcome::Unknown(LAB, hr.0));
    }
}

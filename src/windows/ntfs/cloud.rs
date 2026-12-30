//! Query the existing metadata handle only. Never resolve a path through a provider.
use super::*;
use windows::Win32::Storage::CloudFilters::*;

fn classify(status: windows::core::Result<()>) -> Check<()> {
    match status {
        Ok(()) => Err("sync root"),
        Err(e) if e.code() == ERROR_NOT_A_CLOUD_SYNC_ROOT.to_hresult() => Ok(()),
        Err(_) => Err("sync status unavailable"),
    }
}

fn check(directory: &Owned) -> Check<()> {
    let mut basic = CF_SYNC_ROOT_BASIC_INFO::default();
    // SAFETY: a live directory handle with READ_ATTRIBUTES. BASIC requires
    // exactly this structure. The output is never used, even on success.
    let result = unsafe {
        CfGetSyncRootInfoByHandle(
            directory.0,
            CF_SYNC_ROOT_INFO_BASIC,
            (&raw mut basic).cast(),
            size_of_val(&basic) as u32,
            None,
        )
    };
    if let Err(e) = &result {
        println!("Cloud Files HRESULT 0x{:08X}", e.code().0);
    }
    classify(result)
}

// Separate lab diagnostic. Never infer absence of a provider from a
// generic failure. No successful outcome authorizes a subsequent scan.
pub fn diagnose() -> Check<()> {
    let (target, root) = lab_root()?;
    probe(&root, Some(target))
}

pub(super) fn probe(root: &Owned, target: Option<Volume>) -> Check<()> {
    let vol = identify(root, true)?.VolumeSerialNumber;
    let lab = lookup(root, LAB, true)?;
    let meta = open(Some(root), LAB, true)?;
    verify(root, &meta, LAB, true, vol, lab)?;
    if let Some(target) = target {
        volume::verify(target)?;
    }
    check(&meta)?;
    verify(root, &meta, LAB, true, vol, lab)?;
    if let Some(target) = target {
        volume::verify(target)?;
    }
    Ok(())
}

#[test]
fn sync_root_and_inconclusive_results_block_listing() {
    assert_eq!(classify(Ok(())), Err("sync root"));
    assert_eq!(
        classify(Err(ERROR_NOT_A_CLOUD_SYNC_ROOT.to_hresult().into())),
        Ok(())
    );
    for error in [
        ERROR_INVALID_FUNCTION,
        ERROR_NOT_A_CLOUD_FILE,
        ERROR_ACCESS_DENIED,
        ERROR_INVALID_PARAMETER,
        ERROR_NOT_SUPPORTED,
        ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING,
    ] {
        assert_eq!(
            classify(Err(error.to_hresult().into())),
            Err("sync status unavailable")
        );
    }
}

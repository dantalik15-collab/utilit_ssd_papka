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

pub(super) fn check(directory: &Owned) -> Check<()> {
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
    #[cfg(test)]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            println!(
                "LAB_SYNC local directory status={:?}",
                result.as_ref().err().map(|e| e.code())
            )
        });
    }
    classify(result)
}

#[test]
fn sync_root_and_inconclusive_results_block_listing() {
    assert_eq!(classify(Ok(())), Err("sync root"));
    for error in [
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

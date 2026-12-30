use windows::Win32::{Foundation::*, Security::*, System::Threading::*};

pub struct Owned(pub HANDLE);
impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: constructed only from successful calls transferring ownership.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub type Check<T> = Result<T, &'static str>;

pub fn ordinary_user() -> Check<()> {
    // SAFETY: output values have the sizes required by TokenElevation.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(|_| "token")?;
        let token = Owned(token);
        let mut info = TOKEN_ELEVATION::default();
        let mut len = 0;
        GetTokenInformation(
            token.0,
            TokenElevation,
            Some((&raw mut info).cast()),
            size_of_val(&info) as u32,
            &mut len,
        )
        .map_err(|_| "token elevation")?;
        if len as usize != size_of_val(&info) || info.TokenIsElevated != 0 {
            return Err("requires non-elevated user");
        }
        Ok(())
    }
}

/// Nothing but disposable read-only lab work runs on the worker. On timeout
/// return to main and exit this process without waiting on the provider.
pub fn bounded<T: Send + 'static>(work: impl FnOnce() -> Check<T> + Send + 'static) -> Check<T> {
    with_timeout(work, 3)
}
pub fn with_timeout<T: Send + 'static>(
    work: impl FnOnce() -> Check<T> + Send + 'static,
    seconds: u64,
) -> Check<T> {
    ordinary_user()?;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(work());
        })
        .map_err(|_| "worker")?;
    rx.recv_timeout(std::time::Duration::from_secs(seconds))
        .map_err(|_| "timeout or worker failure")?
}

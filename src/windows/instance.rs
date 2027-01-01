//! One admission per Windows account and diagnostic role. The event is
//! never signalled or waited on. Only a *new* object permits any work.
use crate::common::{self, Owned};
use folder_meter::lab::recovery::Role;
use std::{
    os::windows::io::{FromRawHandle, OwnedHandle},
    sync::OnceLock,
};
use windows::{
    Win32::{
        Foundation::*,
        Security::{Authorization::*, *},
        System::Threading::*,
    },
    core::{PCWSTR, PWSTR},
};

// Static values have no Rust destructor. Keep this one handle until Windows
// tears down the process, including after a worker timeout or an early return.
static ACTIVE: OnceLock<OwnedHandle> = OnceLock::new();

pub fn enter(role: Role) -> common::Check<()> {
    common::ordinary_user()?;
    let lease = reserve(role)?;
    ACTIVE.set(lease).map_err(|_| BUSY)
}

pub const BUSY: &str = "Операция в этом профиле Windows уже выполняется или завершается. Повторите попытку после её завершения";
const UNKNOWN: &str = "Не удалось подтвердить единственность процесса. Работа отменена";

struct Local(HLOCAL);
impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: returned by SID/descriptor conversion or GetSecurityInfo.
        unsafe {
            let _ = LocalFree(Some(self.0));
        }
    }
}

#[repr(C)]
struct User {
    info: TOKEN_USER,
    storage: [u8; SECURITY_MAX_SID_SIZE as usize],
}

pub fn reserve(role: Role) -> common::Check<OwnedHandle> {
    // Same name across versions and logon sessions. Never contend with
    // live diagnostics during tests, and never log the account SID.
    reserve_in(role, if cfg!(test) { "Test" } else { "Diagnostic" })
}

fn reserve_in(role: Role, scope: &str) -> common::Check<OwnedHandle> {
    let mut user = User {
        info: TOKEN_USER::default(),
        storage: [0; SECURITY_MAX_SID_SIZE as usize],
    };
    let mut token = HANDLE::default();
    let mut len = 0;
    // SAFETY: query our process token only. The aligned buffer includes
    // space for the largest SID and stays in place through owner validation.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(|_| UNKNOWN)?;
        let token = Owned(token);
        GetTokenInformation(
            token.0,
            TokenUser,
            Some((&raw mut user).cast()),
            size_of_val(&user) as u32,
            &mut len,
        )
        .map_err(|_| UNKNOWN)?;
        let sid = user.info.User.Sid;
        if (len as usize) < size_of::<TOKEN_USER>()
            || len as usize > size_of_val(&user)
            || sid.0.is_null()
            || !IsValidSid(sid).as_bool()
        {
            return Err(UNKNOWN);
        }
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(sid, &mut text).map_err(|_| UNKNOWN)?;
        let _text = Local(HLOCAL(text.0.cast()));
        let account = text.to_string().map_err(|_| UNKNOWN)?;
        let module = match role {
            Role::Scanner => "Scanner",
            Role::Shell => "Shell",
        };
        let name: Vec<_> = format!("Global\\FolderMeter.{scope}.{module}.{account}\0")
            .encode_utf16()
            .collect();
        // Fixed owner and protected DACL. RC permits inspection of the
        // owner, without granting signal, reset or synchronization rights.
        let acl: Vec<_> = format!("O:{account}D:P(A;;RC;;;{account})\0")
            .encode_utf16()
            .collect();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(acl.as_ptr()),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
        .map_err(|_| UNKNOWN)?;
        let _descriptor = Local(HLOCAL(descriptor.0));
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        SetLastError(ERROR_SUCCESS);
        let event = CreateEventExW(
            Some(&attributes),
            PCWSTR(name.as_ptr()),
            CREATE_EVENT(0),
            SYNCHRONIZATION_READ_CONTROL.0,
        )
        .map_err(|_| UNKNOWN)?;
        let status = GetLastError();
        let lease = OwnedHandle::from_raw_handle(event.0);
        let mut owner = PSID::default();
        let mut actual = PSECURITY_DESCRIPTOR::default();
        GetSecurityInfo(
            event,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut actual),
        )
        .ok()
        .map_err(|_| UNKNOWN)?;
        let _actual = Local(HLOCAL(actual.0));
        if owner.0.is_null() || EqualSid(owner, sid).is_err() {
            return Err(UNKNOWN);
        }
        match status {
            ERROR_SUCCESS => Ok(lease),
            ERROR_ALREADY_EXISTS => Err(BUSY),
            _ => Err(UNKNOWN),
        }
    }
}

#[test]
fn simultaneous_starts_have_a_single_winner_per_role() {
    use std::{os::windows::io::AsRawHandle, sync::Barrier, thread};

    let scope = format!("Race.{}", std::process::id());
    for role in [Role::Scanner, Role::Shell] {
        let start = Barrier::new(8);
        let results = thread::scope(|s| {
            let workers: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        start.wait();
                        reserve_in(role, &scope)
                    })
                })
                .collect();
            // Keep the winning handle live until all contenders finish.
            workers
                .into_iter()
                .map(|w| w.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(results.iter().filter(|r| matches!(r, Err(BUSY))).count(), 7);
        let winner = results.iter().find_map(|r| r.as_ref().ok()).unwrap();
        let mut flags = 0;
        // SAFETY: the winning handle stays in results until the query completes.
        unsafe { GetHandleInformation(HANDLE(winner.as_raw_handle()), &mut flags).unwrap() };
        assert_eq!(flags & HANDLE_FLAG_INHERIT.0, 0);
        drop(results);
        for _ in 0..64 {
            let _lease = reserve_in(role, &scope).unwrap();
            assert_eq!(reserve_in(role, &scope).unwrap_err(), BUSY);
        }
    }
    println!(
        "LAB_INSTANCE contenders=8 winners=1 roles=2 inherited_by_default=0 reopen_per_role=64"
    );
}

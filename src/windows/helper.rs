//! Test harness only. A single-threaded controller launches its own image.
//! Never launch an arbitrary path, attach to an existing process or retry
//! without the required attributes.
use crate::{common::Owned, instance};
use folder_meter::lab::recovery::{Demand, Role as Module, Step, Supervisor, Ticket};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        System::{
            JobObjects::*,
            Pipes::CreatePipe,
            SystemServices::PROCESS_MITIGATION_CHILD_PROCESS_POLICY,
            Threading::*,
            WindowsProgramming::{
                PROCESS_CREATION_CHILD_PROCESS_RESTRICTED, QueryUnbiasedInterruptTime,
            },
        },
    },
    core::{BOOL, PCWSTR, PWSTR},
};

const CASE: &str =
    "ntfs::tree::indicators::native_private_pipe_delivers_only_a_complete_nested_snapshot";
const OWNER: &str = "FOLDER_METER_TEST_CONTROLLER";
const WORKER: &str = "FOLDER_METER_TEST_PIPE_RENDERER";
const STOP_MS: u32 = 3000;

pub enum Role {
    Supervisor,
    Controller,
    OwnerExit,
    Render,
    Stall,
}

pub fn role() -> Role {
    if std::env::var_os(WORKER).is_none() && std::env::var_os(OWNER).is_none() {
        return Role::Supervisor;
    }
    assert!(
        std::env::args_os()
            .skip(1)
            .eq(["--exact", CASE, "--nocapture", "--test-threads=1"])
    );
    match (
        std::env::var(WORKER).as_deref(),
        std::env::var(OWNER).as_deref(),
    ) {
        (Ok("paint"), Err(_)) => Role::Render,
        (Ok("stall"), Err(_)) => Role::Stall,
        (Err(_), Ok("snapshot")) => Role::Controller,
        (Err(_), Ok("owner-exit")) => Role::OwnerExit,
        _ => panic!("invalid test role"),
    }
}

struct Attributes(LPPROC_THREAD_ATTRIBUTE_LIST);
impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: created only after successful initialization, dropped
        // before the backing storage and all three attribute values.
        unsafe { DeleteProcThreadAttributeList(self.0) }
    }
}

pub struct Renderer {
    pub id: u32,
    input: File,
    output: File,
    requests: File,
    // Close the sole job handle before releasing the process on unwind.
    _job: Owned,
    process: Owned,
}

// Child stdio must support synchronous ReadFile/WriteFile with no OVERLAPPED.
fn stdio_pipe() -> (File, File) {
    let (mut read, mut write) = (HANDLE::default(), HANDLE::default());
    // SAFETY: CreatePipe returns two distinct non-inheritable synchronous
    // endpoints. Transfer each exactly once to a File for RAII.
    unsafe {
        CreatePipe(&mut read, &mut write, None, 4096).expect("create stdio pipe");
        (
            File::from_raw_handle(read.0),
            File::from_raw_handle(write.0),
        )
    }
}

pub fn launch(stall: bool) -> Renderer {
    assert!(matches!(role(), Role::Controller | Role::OwnerExit));
    restricted(CASE, if stall { "stall" } else { "paint" })
}

fn restricted(case: &str, mode: &str) -> Renderer {
    spawn_restricted(case, mode, None)
}

// Acquire before CreateProcessW. If Windows rejects the reservation, no
// helper is created. The child retains its copy through process teardown.
fn reserved_scanner() -> crate::common::Check<Renderer> {
    let lease = instance::reserve(Module::Scanner)?;
    Ok(spawn_restricted(CASE, "stall", Some(lease)))
}

fn spawn_restricted(case: &str, mode: &str, lease: Option<OwnedHandle>) -> Renderer {
    let image = std::env::current_exe().unwrap();
    assert!(image.is_absolute());
    let mut path: Vec<u16> = image.as_os_str().encode_wide().collect();
    assert!(!path.contains(&34) && !path.contains(&0));
    path.push(0);
    let mut args = vec![34];
    args.extend_from_slice(&path[..path.len() - 1]);
    args.extend(format!("\" --exact {case} --nocapture --test-threads=1\0").encode_utf16());
    let mut env: Vec<u16> = format!("{WORKER}={mode}\0SystemRoot=")
        .encode_utf16()
        .collect();
    env.extend(std::env::var_os("SystemRoot").unwrap().encode_wide());
    env.extend([0, 0]);

    let (stdin, input) = stdio_pipe();
    let (output, stdout) = stdio_pipe();
    let (requests, stderr) = stdio_pipe();
    let pipes = [
        HANDLE(stdin.as_raw_handle()),
        HANDLE(stdout.as_raw_handle()),
        HANDLE(stderr.as_raw_handle()),
    ];
    // SAFETY: the controller runs a single test and never launches another
    // process concurrently. Child endpoints are dropped on return or panic.
    unsafe {
        let job = Owned(CreateJobObjectW(None, PCWSTR::null()).expect("create private job"));
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )
        .expect("set job limits");
        let mut allowed = pipes.to_vec();
        if let Some(marker) = &lease {
            allowed.push(HANDLE(marker.as_raw_handle()));
        }
        for &h in &allowed {
            SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)
                .expect("pipe inheritance");
        }
        let jobs = [job.0];
        let policy = PROCESS_CREATION_CHILD_PROCESS_RESTRICTED;
        let values = [
            (
                PROC_THREAD_ATTRIBUTE_JOB_LIST,
                jobs.as_ptr().cast(),
                size_of_val(&jobs),
            ),
            (
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                allowed.as_ptr().cast(),
                size_of_val(allowed.as_slice()),
            ),
            (
                PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY,
                (&raw const policy).cast(),
                size_of_val(&policy),
            ),
        ];
        let count = values.len() as u32;
        let mut bytes = 0;
        InitializeProcThreadAttributeList(None, count, None, &mut bytes).unwrap_err();
        assert!((1..=65536).contains(&bytes));
        let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        let ptr = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
        InitializeProcThreadAttributeList(Some(ptr), count, None, &mut bytes)
            .expect("attribute storage");
        let list = Attributes(ptr);
        for (key, value, len) in values {
            UpdateProcThreadAttribute(list.0, 0, key as usize, Some(value), len, None, None)
                .unwrap_or_else(|e| panic!("attribute {key}: {e}"));
        }
        let startup = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                cb: size_of::<STARTUPINFOEXW>() as u32,
                dwFlags: STARTF_USESTDHANDLES,
                hStdInput: pipes[0],
                hStdOutput: pipes[1],
                hStdError: pipes[2],
                ..Default::default()
            },
            lpAttributeList: list.0,
        };
        let mut info = PROCESS_INFORMATION::default();
        CreateProcessW(
            PCWSTR(path.as_ptr()),
            Some(PWSTR(args.as_mut_ptr())),
            None,
            None,
            true,
            // No console host in this one-process job. All stdio uses pipes.
            EXTENDED_STARTUPINFO_PRESENT | DETACHED_PROCESS | CREATE_UNICODE_ENVIRONMENT,
            Some(env.as_ptr().cast()),
            PCWSTR::null(),
            &startup.StartupInfo,
            &mut info,
        )
        .expect("create restricted renderer");
        let process = Owned(info.hProcess);
        drop(Owned(info.hThread));
        let mut member = BOOL::default();
        for (handle, expected) in [(process.0, true), (GetCurrentProcess(), false)] {
            IsProcessInJob(handle, Some(job.0), &mut member).unwrap();
            assert_eq!(member.as_bool(), expected);
        }
        Renderer {
            id: info.dwProcessId,
            input,
            output,
            requests,
            _job: job,
            process,
        }
    }
}

pub fn check_policy() {
    let mut policy = PROCESS_MITIGATION_CHILD_PROCESS_POLICY::default();
    // SAFETY: query our own process into the corresponding SDK structure.
    unsafe {
        GetProcessMitigationPolicy(
            GetCurrentProcess(),
            ProcessChildProcessPolicy,
            (&raw mut policy).cast(),
            size_of_val(&policy),
        )
        .unwrap();
        assert_eq!(policy.Anonymous.Flags & 1, 1, "NoChildProcessCreation");
    }
}

fn receive<const N: usize>(
    mut pipe: impl Read + Send + 'static,
    seconds: u64,
    last: bool,
) -> io::Result<[u8; N]> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut packet = [0; N];
        let result = pipe.read_exact(&mut packet).map(|_| packet);
        let _ = tx.send(result);
        // An early drain would steal the receipt from the next bounded read.
        if !last {
            return;
        }
        let mut diagnostics = Vec::new();
        let _ = pipe.take(4096).read_to_end(&mut diagnostics);
        if !diagnostics.is_empty() {
            println!("{}", String::from_utf8_lossy(&diagnostics));
        }
    });
    rx.recv_timeout(Duration::from_secs(seconds))
        .expect("handshake timeout")
}

impl Renderer {
    pub fn prepare<const N: usize>(&mut self, message: &[u8; N]) -> [u8; N] {
        self.input.write_all(message).unwrap();
        receive(self.requests.try_clone().unwrap(), 3, true).expect("missing raster receipt")
    }

    pub fn packet<const N: usize>(&self) -> [u8; N] {
        receive(self.requests.try_clone().unwrap(), 10, false).unwrap_or_else(|e| {
            let mut code = 0;
            // SAFETY: both handles are held for the duration of this query.
            unsafe {
                let state = WaitForSingleObject(self.process.0, STOP_MS);
                GetExitCodeProcess(self.process.0, &mut code).unwrap();
                let mut log = String::new();
                if state == WAIT_OBJECT_0 {
                    let _ = (&self.output).take(4096).read_to_string(&mut log);
                }
                panic!("renderer handshake: {e}, exit=0x{code:08X}, stdout={log}");
            }
        })
    }
}

pub fn finish(child: Renderer, message: &[u8]) -> String {
    let Renderer {
        mut input,
        mut output,
        process,
        _job,
        ..
    } = child;
    input.write_all(message).unwrap();
    drop(input);
    let mut code = 0;
    // SAFETY: the original process handle is live through both calls.
    unsafe {
        assert_eq!(WaitForSingleObject(process.0, STOP_MS), WAIT_OBJECT_0);
        GetExitCodeProcess(process.0, &mut code).unwrap();
    }
    let mut log = String::new();
    if let Err(e) = output.read_to_string(&mut log) {
        assert_eq!(e.kind(), io::ErrorKind::BrokenPipe);
    }
    assert_eq!(code, 0, "{log}");
    log
}

pub fn active_time() -> Duration {
    let mut ticks = 0;
    // SAFETY: local output receives the awake time in 100 ns units.
    assert!(unsafe { QueryUnbiasedInterruptTime(&mut ticks) }.as_bool());
    Duration::from_millis(ticks / 10_000)
}

// Waits run only in the isolated test controller. An independent helper
// remains blocked on its own input until we close it normally.
pub fn recover_stalled() -> (Supervisor, Ticket) {
    let other = launch(false);
    let _ = other.packet::<{ folder_meter::lab::delivery::REQUEST }>();
    let mut guard = Supervisor::new(Module::Shell);
    let started = active_time();
    let first = guard.start(started, Demand::Automatic).unwrap();
    let stalled = launch(true);
    assert_eq!(stalled.packet::<1>(), [1]);
    let Renderer {
        input,
        _job: job,
        process,
        ..
    } = stalled;
    let wait = |ms| {
        // SAFETY: keep the original process handle throughout shutdown.
        unsafe { WaitForSingleObject(process.0, ms) }
    };
    let mut input = Some(input);
    let mut stopped = None;
    loop {
        let now = active_time();
        match guard.poll(first, now) {
            Step::Wait(left) => {
                let ms = u32::try_from(left.as_millis()).unwrap();
                assert_eq!(wait(ms), WAIT_TIMEOUT);
            }
            Step::Stop => {
                assert!(!guard.accepts(first, now));
                assert!(stopped.replace(now).is_none());
                drop(input.take().unwrap());
            }
            Step::CloseJob => break,
            step => panic!("unexpected shell action {step:?}"),
        }
    }
    let closing = active_time();
    let stopped = stopped.unwrap();
    assert!(stopped - started >= Duration::from_secs(3));
    assert!(closing - stopped >= Duration::from_secs(3));
    assert_eq!(wait(0), WAIT_TIMEOUT);
    let before_close = Instant::now();
    drop(job);
    assert!(guard.start(active_time(), Demand::Manual).is_none());
    assert_eq!(wait(STOP_MS), WAIT_OBJECT_0);
    let close_us = before_close.elapsed().as_micros();
    let confirmed = active_time();
    assert!(guard.exited(first, confirmed, false));
    assert!(guard.start(confirmed, Demand::Automatic).is_none());
    // SAFETY: this is the other helper's original handle, still owned here.
    assert_eq!(
        unsafe { WaitForSingleObject(other.process.0, 0) },
        WAIT_TIMEOUT
    );
    assert!(finish(other, &[]).contains("LAB_PIPE_CLOSED"));
    let delay = Duration::from_secs(1);
    while let Some(left) = delay.checked_sub(active_time() - confirmed) {
        if left.is_zero() {
            break;
        }
        std::thread::sleep(left);
    }
    let now = active_time();
    let fresh = guard.start(now, Demand::Automatic).unwrap();
    assert_ne!(first, fresh);
    assert!(!guard.accepts(first, now));
    assert!(!guard.exited(first, now, false));
    assert!(guard.accepts(fresh, now));
    // Exercise the NTFS diagnostic stream even on a quiet test volume.
    eprintln!(
        "LAB_RECOVERY stall_ms={} grace_ms={} close_us={close_us} retry_ms={} peer_alive=1 stale=0",
        (stopped - started).as_millis(),
        (closing - stopped).as_millis(),
        (now - confirmed).as_millis()
    );
    (guard, fresh)
}

// Controller exits without dropping its job or closing the pipes explicitly.
// The renderer is sleeping independently of the pipe, so EOF cannot stop it.
pub fn leave_stalled_renderer() -> ! {
    // An unrelated inheritable pipe must be excluded by HANDLE_LIST.
    // EOF while the child is still alive proves it held no writer.
    let (mut probe, extra) = stdio_pipe();
    // SAFETY: this test owns both endpoints throughout process creation.
    unsafe {
        SetHandleInformation(
            HANDLE(extra.as_raw_handle()),
            HANDLE_FLAG_INHERIT.0,
            HANDLE_FLAG_INHERIT,
        )
        .unwrap();
    }
    let child = reserved_scanner().unwrap();
    // The controller no longer holds the marker. Only the stalled child
    // can keep the reservation alive at this point.
    assert!(matches!(reserved_scanner(), Err(instance::BUSY)));
    drop(extra);
    assert_eq!(child.packet::<1>(), [1]);
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let eof = match probe.read(&mut [0]) {
            Ok(0) => true,
            Err(e) => e.kind() == io::ErrorKind::BrokenPipe,
            _ => false,
        };
        let _ = tx.send(eof);
    });
    assert!(
        rx.recv_timeout(Duration::from_secs(3))
            .expect("unexpected inherited writer")
    );
    let mut ready = *b"JOB1....";
    ready[4..].copy_from_slice(&child.id.to_le_bytes());
    io::stderr().write_all(&ready).unwrap();
    let mut ack = [0];
    io::stdin().read_exact(&mut ack).unwrap();
    assert_eq!(ack, [1]);
    std::process::exit(73)
}

fn controller(case: &str, mode: &str) -> Command {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", case, "--nocapture", "--test-threads=1"])
        .env_remove(WORKER)
        .env(OWNER, mode);
    cmd
}

fn run_controller(case: &str, mode: &str) {
    let mut child = controller(case, mode).stdin(Stdio::null()).spawn().unwrap();
    // SAFETY: this is the original handle of our test controller.
    let state = unsafe { WaitForSingleObject(HANDLE(child.as_raw_handle()), 30_000) };
    if state != WAIT_OBJECT_0 {
        // Only this test process, identified by its retained Child handle.
        let _ = child.kill();
        panic!("{mode} controller did not finish: {state:?}");
    }
    assert!(child.wait().unwrap().success());
}

pub fn supervise() {
    // Keep diagnostics separate from the binary owner-exit handshake.
    run_controller(CASE, "snapshot");
    let mut owner = controller(CASE, "owner-exit")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let ready = receive::<8>(owner.stderr.take().unwrap(), 10, true).expect("owner handshake");
    assert_eq!(&ready[..4], b"JOB1", "controller failed, {ready:?}");
    let pid = u32::from_le_bytes(ready[4..].try_into().unwrap());
    // Simulate a fresh app checking both roles from a separate process.
    assert_eq!(
        instance::reserve(Module::Scanner).unwrap_err(),
        instance::BUSY
    );
    let independent = instance::reserve(Module::Shell).unwrap();
    // SAFETY: the owner still holds the original handle and is waiting for
    // our acknowledgement. Only request permission to wait, never to kill.
    unsafe {
        let observed = Owned(OpenProcess(PROCESS_SYNCHRONIZE, false, pid).unwrap());
        assert_eq!(WaitForSingleObject(observed.0, 0), WAIT_TIMEOUT);
        let start = Instant::now();
        owner.stdin.take().unwrap().write_all(&[1]).unwrap();
        assert_eq!(
            WaitForSingleObject(HANDLE(owner.as_raw_handle()), STOP_MS),
            WAIT_OBJECT_0
        );
        assert_eq!(owner.wait().unwrap().code(), Some(73));
        let remaining = STOP_MS.saturating_sub(start.elapsed().as_millis() as u32);
        assert_eq!(WaitForSingleObject(observed.0, remaining), WAIT_OBJECT_0);
        println!(
            "LAB_JOB owner_exit=73 helper_exit_us={} no_child=1 outside_owner=1 extra_pipe=excluded",
            start.elapsed().as_micros()
        );
    }
    let _next = instance::reserve(Module::Scanner).unwrap();
    assert_eq!(
        instance::reserve(Module::Shell).unwrap_err(),
        instance::BUSY
    );
    drop(independent);
    println!(
        "LAB_INSTANCE prelaunch=blocked separate_process=blocked peer=independent after_exit=ready"
    );
}

// Keep deliberate stalls and emergency exit inside one disposable process.
// The single-threaded controller owns the only handle to its private job.
#[test]
fn native_ui_response() {
    const UI: &str = "helper::native_ui_response";
    let worker = std::env::var_os(WORKER);
    let owner = std::env::var_os(OWNER);
    if worker.is_none() && owner.is_none() {
        return run_controller(UI, "ui");
    }
    assert!(
        std::env::args_os()
            .skip(1)
            .eq(["--exact", UI, "--nocapture", "--test-threads=1"])
    );
    if let Some(worker) = worker {
        assert_eq!(worker, "ui");
        assert!(owner.is_none());
        check_policy();
        crate::ui_probe::run();
    }
    assert_eq!(owner.unwrap(), "ui");
    let child = restricted(UI, "ui");
    let mut code = 0;
    // SAFETY: retain the original process and job handles across both calls.
    unsafe {
        assert_eq!(WaitForSingleObject(child.process.0, 18_000), WAIT_OBJECT_0);
        GetExitCodeProcess(child.process.0, &mut code).unwrap();
    }
    if !(38_001..=38_500).contains(&code) {
        let mut detail = String::new();
        let _ = child.requests.take(4096).read_to_string(&mut detail);
        panic!("watchdog child exit {code:#x} {detail}");
    }
    println!(
        "LAB_UI_WATCH idle=1 busy=1 gap=survived delayed=ack stall_ms={} restarts=0",
        code - 35_000
    );
}

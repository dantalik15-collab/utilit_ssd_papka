use folder_meter::lab::recovery::{Demand::*, Role::*, Step::*, Supervisor};
use std::time::Duration;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

#[test]
fn no_heartbeat_or_late_reply_can_rescue_an_expired_call() {
    let mut shell = Supervisor::new(Shell);
    let id = shell.start(ms(0), Automatic).unwrap();
    assert!(shell.progress(id, ms(100), 1));
    for n in 101..3100 {
        assert!(!shell.progress(id, ms(n), n % 2));
        assert_eq!(shell.poll(id, ms(n)), Wait(ms(3100 - n)));
    }
    assert!(!shell.accepts(id, ms(3100)));
    assert!(!shell.progress(id, ms(3100), 2));
    shell.waiting(id, ms(3100), true);
    assert_eq!(shell.poll(id, ms(3100)), Stop);
    assert_eq!(shell.poll(id, ms(6099)), Wait(ms(1)));
    assert_eq!(shell.poll(id, ms(6100)), CloseJob);
    for now in [6100, 9100, 100000] {
        assert_eq!(shell.poll(id, ms(now)), Park);
        assert!(shell.start(ms(now), Manual).is_none());
    }
    assert!(shell.exited(id, ms(100000), true));
    assert!(shell.start(ms(100999), Automatic).is_none());
    assert!(shell.start(ms(101000), None).is_none());
    let fresh = shell.start(ms(101000), Automatic).unwrap();
    assert_ne!(fresh, id);
    assert!(!shell.exited(id, ms(101000), false));
    assert!(!shell.accepts(id, ms(101000)));
    assert!(!shell.progress(id, ms(101001), 200));
    assert_eq!(shell.poll(id, ms(104000)), Park);
    assert_eq!(shell.poll(fresh, ms(104000)), Stop);
}

#[test]
fn large_scan_keeps_progress_and_idle_wait_preserves_remaining_time() {
    let mut scan = Supervisor::new(Scanner);
    let id = scan.start(ms(0), Automatic).unwrap();
    for i in 1..=100 {
        assert!(scan.progress(id, ms(i * 29000), i));
    }
    scan.waiting(id, ms(2929998), true);
    scan.waiting(id, ms(3000000), true);
    assert_eq!(scan.poll(id, ms(5000000)), Park);
    assert!(!scan.accepts(id, ms(5000000)));
    scan.waiting(id, ms(6000000), false);
    scan.waiting(id, ms(6000001), false);
    assert_eq!(scan.poll(id, ms(6000001)), Wait(ms(1)));
    assert_eq!(scan.poll(id, ms(6000002)), Cancel);
    assert!(!scan.progress(id, ms(6000003), 101));
    assert_eq!(scan.poll(id, ms(6003001)), Wait(ms(1)));
    assert_eq!(scan.poll(id, ms(6003002)), Stop);
    assert_eq!(scan.poll(id, ms(6006002)), CloseJob);
    assert!(scan.exited(id, ms(6006003), false));
    assert!(scan.start(ms(7000000), Automatic).is_none());
    assert!(scan.start(ms(7000000), Manual).is_some());
}

#[test]
fn scanner_exits_before_force_or_timer_and_stays_manual() {
    for poll in [false, true] {
        let mut scan = Supervisor::new(Scanner);
        let id = scan.start(ms(0), Automatic).unwrap();
        if poll {
            assert_eq!(scan.poll(id, ms(30000)), Cancel);
        }
        assert!(scan.exited(id, ms(30001), true));
        assert_eq!(scan.poll(id, ms(40000)), Park);
        assert!(scan.start(ms(50000), Automatic).is_none());
    }
}

#[test]
fn rolling_fault_window_includes_timeout_even_if_exit_is_delayed() {
    for (delta, retry) in [(59999, false), (60000, false), (60001, true)] {
        let mut s = Supervisor::new(Shell);
        let first = s.start(ms(0), Automatic).unwrap();
        s.exited(first, ms(1), false);
        let second = s.start(ms(delta - 2999), Automatic).unwrap();
        assert_eq!(s.poll(second, ms(delta + 1)), Stop);
        assert_eq!(s.poll(second, ms(delta + 3001)), CloseJob);
        s.exited(second, ms(90000), false);
        assert_eq!(s.start(ms(91000), Automatic).is_some(), retry);
    }
}

#[test]
fn successful_work_and_manual_requests_do_not_refill_the_session_budget() {
    let mut s = Supervisor::new(Shell);
    for n in 0..3 {
        let t = ms(n * 70000);
        let id = s.start(t, Automatic).unwrap();
        assert!(s.exited(id, t, false));
        let next = s.start(t + ms(1000), Automatic);
        if n < 2 {
            assert!(s.exited(next.unwrap(), t + ms(1001), true));
        } else {
            assert!(next.is_none());
        }
    }
    let id = s.start(ms(240000), Manual).unwrap();
    assert!(s.exited(id, ms(240001), false));
    assert!(s.start(ms(250000), Automatic).is_none());
}

#[test]
fn independent_roles_and_irreversible_shutdown() {
    let mut scan = Supervisor::new(Scanner);
    let mut shell = Supervisor::new(Shell);
    let a = scan.start(ms(0), Automatic).unwrap();
    let b = shell.start(ms(0), Automatic).unwrap();
    assert!(!scan.accepts(b, ms(1)));
    assert!(!shell.exited(a, ms(1), true));
    shell.block();
    assert_eq!(shell.poll(b, ms(2)), Stop);
    assert!(!shell.accepts(b, ms(2)));
    assert!(shell.exited(b, ms(3), true));
    for demand in [Automatic, Manual] {
        assert!(shell.start(ms(5000), demand).is_none());
    }
    assert!(scan.accepts(a, ms(5000)));
    assert!(scan.exited(a, ms(5001), false));
    scan.block();
    assert!(scan.start(ms(6001), Automatic).is_none());
}

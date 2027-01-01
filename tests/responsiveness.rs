use folder_meter::lab::responsiveness::{Monitor, Signal, Step::*};
use std::time::Duration;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

#[test]
fn three_seconds_is_not_yet_a_timeout_and_expiration_is_one_shot() {
    let signal = Signal::default();
    let mut m = Monitor::new(&signal);
    assert_eq!(m.sample(ms(0)), Post(1));
    for n in 1..=3000 {
        assert_eq!(m.sample(ms(n)), Wait);
    }
    assert_eq!(m.sample(ms(3001)), Unresponsive(ms(3001)));
    assert!(!signal.acknowledge(1));
    assert_eq!(m.sample(ms(3002)), Stopped);
}

#[test]
fn slow_dispatch_and_stale_or_repeated_acknowledgements() {
    let signal = Signal::default();
    let mut m = Monitor::new(&signal);
    for seq in 1..=1000 {
        let now = 3000 * (u64::from(seq) - 1);
        assert_eq!(m.sample(ms(now)), Post(seq));
        for n in 1..=6 {
            assert_eq!(m.sample(ms(now + 500 * n)), Wait);
        }
        assert!(!signal.acknowledge(seq - 1));
        assert!(!signal.acknowledge(seq + 1));
        assert!(signal.acknowledge(seq));
        assert!(!signal.acknowledge(seq));
    }
}

#[test]
fn suspension_and_clock_rollback_restart_only_the_evidence_interval() {
    for resume in [0, 3501, 3600000, 86400000] {
        let signal = Signal::default();
        let mut m = Monitor::new(&signal);
        assert_eq!(m.sample(ms(0)), Post(1));
        for n in 1..=6 {
            assert_eq!(m.sample(ms(500 * n)), Wait);
        }
        assert_eq!(m.sample(ms(resume)), Wait);
        for n in 0..=6 {
            assert_eq!(m.sample(ms(resume + 500 * n)), Wait);
        }
        assert!(signal.acknowledge(1));
        assert_eq!(m.sample(ms(resume + 3001)), Post(2));
    }
}

#[test]
fn paused_clock_does_not_accumulate_elapsed_time_or_queue_more_probes() {
    let signal = Signal::default();
    let mut m = Monitor::new(&signal);
    assert_eq!(m.sample(ms(0)), Post(1));
    for _ in 0..10000 {
        assert_eq!(m.sample(ms(100)), Wait);
    }
    for n in 1..=30 {
        assert_eq!(
            m.sample(ms(100 + n * 100)),
            if n == 30 {
                Unresponsive(ms(3100))
            } else {
                Wait
            }
        );
    }
}

#[test]
fn stop_before_or_after_post_prevents_further_actions() {
    for armed in [false, true] {
        let signal = Signal::default();
        let mut m = Monitor::new(&signal);
        if armed {
            assert_eq!(m.sample(ms(0)), Post(1));
        }
        signal.stop();
        assert!(!signal.acknowledge(1));
        for n in 1..=40 {
            assert_eq!(m.sample(ms(n * 100)), Stopped);
        }
    }
}

#[test]
fn acknowledgement_and_timeout_have_only_one_winner() {
    for _ in 0..128 {
        let signal = Signal::default();
        let mut m = Monitor::new(&signal);
        assert_eq!(m.sample(ms(0)), Post(1));
        for n in 1..=6 {
            assert_eq!(m.sample(ms(n * 500)), Wait);
        }
        std::thread::scope(|scope| {
            let ui = scope.spawn(|| signal.acknowledge(1));
            let expired = matches!(m.sample(ms(3001)), Unresponsive(_));
            assert_ne!(ui.join().unwrap(), expired);
        });
    }
}

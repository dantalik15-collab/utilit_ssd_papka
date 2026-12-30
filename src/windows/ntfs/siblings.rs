//! Test only. Compare the same two large neighbours and one small folder
//! with a new watch, snapshot and empty application cache on each pass.
use super::{tests::Fixture, *};
use windows::Win32::System::Threading::THREAD_MODE_BACKGROUND_END;

const COUNTS: [u32; 3] = [4096, 4096, 16];
const PAIRS: usize = 40;

pub(super) fn run(hosted: bool) {
    let mut f = Fixture::create("siblings");
    let mut expected = [0; 3];
    for (slot, count) in COUNTS.into_iter().enumerate() {
        let dir = f.branch(slot);
        for n in 0..count {
            expected[slot] += f.write(dir.join(format!("item-{n:04}.bin")), 4096);
        }
    }
    let root = f.handle();
    let target = hosted.then(|| device().expect("runner drive"));
    let plans = [Schedule::ShortStart, Schedule::default()];
    let mut times = [[[Duration::ZERO; PAIRS]; 2]; 2];
    let mut retries = [0; 2];
    // SAFETY: this is a dedicated test thread. Restore its priority below.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN).unwrap() };
    for pair in 0..=PAIRS {
        for turn in 0..2 {
            let plan = (pair + turn) % 2;
            let mut outline = Builder::lab();
            let mut first = None;
            let mut resets = 0;
            ITEM_OPENS.set(0);
            let start = Instant::now();
            let (session, rows) = cold_with(
                &root,
                target,
                &UNINTERRUPTED,
                plans[plan],
                Some(&mut outline),
                &mut |_| {},
                |event| match event {
                    None => {
                        resets += 1;
                        first = None;
                        ITEM_OPENS.set(0);
                    }
                    Some((slot, _)) if first.is_none() => {
                        first = Some(start.elapsed());
                        assert_eq!(slot, 2);
                        assert_eq!(ITEM_OPENS.get(), [272, 50][plan]);
                    }
                    Some(_) => {}
                },
            )
            .unwrap();
            let all = start.elapsed();
            assert_eq!(rows.map(|row| row.visited), COUNTS);
            assert_eq!(rows.map(|row| row.size), expected.map(Size::Complete));
            assert_eq!(ITEM_OPENS.get(), COUNTS.iter().sum::<u32>());
            session.boundary().unwrap();
            drop(session);
            let report = outline.finish(rows).unwrap();
            for (slot, count) in COUNTS.into_iter().enumerate() {
                let folder = &report.folders()[slot + 1];
                assert_eq!((folder.files(), folder.direct()), (count, expected[slot]));
            }
            if pair > 0 {
                retries[plan] += resets;
                times[plan][0][pair - 1] = first.unwrap();
                times[plan][1][pair - 1] = all;
            }
        }
    }
    // SAFETY: matches the background request on this same test thread.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END).unwrap() };
    for (index, plan) in plans.into_iter().enumerate() {
        for (stage, mut values) in ["first", "all"].into_iter().zip(times[index]) {
            values.sort_unstable();
            let p = |rank: usize| values[(rank * PAIRS).div_ceil(100) - 1].as_nanos();
            println!(
                "LAB_SIBLINGS plan={plan:?} stage={stage} n={PAIRS} retries={} p50_ns={} p95_ns={} max_ns={}",
                retries[index],
                p(50),
                p(95),
                p(100)
            );
        }
    }
    let path = f.branch(0);
    drop(root);
    drop(f);
    assert!(
        !path
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .try_exists()
            .unwrap()
    );
    println!("LAB_SIBLINGS cleanup=ok");
}

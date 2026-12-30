//! Dedicated NTFS stress test. Never compiled into a shipped executable.
use super::{tests::Fixture, *};
use std::{fs, path::PathBuf};

// Remember only the successful prefix in each new directory. No recursive
// deletion, no existing files and no list of 100,000 paths in the meter.
struct EmptyFiles {
    dir: PathBuf,
    count: u32,
}
impl Drop for EmptyFiles {
    fn drop(&mut self) {
        for n in 0..self.count {
            let _ = fs::remove_file(self.dir.join(format!("e{n:02}")));
        }
    }
}

pub(super) fn run(hosted: bool) {
    let mut f = Fixture::create("large");
    let base = f.branch(0);
    let mut files = Vec::with_capacity(1000);
    let mut expected = 0;
    for group in 0..10 {
        let parent = f.dir(&base, &format!("group{group}"));
        for child in 0..100 {
            let dir = if child == 0 {
                parent.clone()
            } else {
                f.dir(&parent, &format!("d{child:02}"))
            };
            expected += f.write(dir.join("payload.bin"), 4096 * (1 + child % 3));
            let mut batch = EmptyFiles { dir, count: 0 };
            for n in 0..99 {
                drop(fs::File::create_new(batch.dir.join(format!("e{n:02}"))).unwrap());
                batch.count += 1;
            }
            files.push(batch);
        }
    }
    assert!(expected > 0);
    for batch in files.iter().rev() {
        drop(fs::read_dir(&batch.dir).unwrap());
    }
    let root = f.handle();
    let target = hosted.then(|| device().expect("runner drive"));
    // SAFETY: this test process has a single dedicated scanner worker.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN).unwrap() };
    for pass in ["large_first", "large_repeat"] {
        let mut meter = resources::Meter::start();
        let mut outline = Builder::lab();
        let mut progress = 0;
        let mut resets = 0;
        let mut delivered = Vec::new();
        let (mut session, rows) = cold_with(
            &root,
            target,
            &UNINTERRUPTED,
            Schedule::default(),
            Some(&mut outline),
            &mut |count| {
                progress = count;
                meter.observe();
            },
            |event| match event {
                None => {
                    resets += 1;
                    delivered.clear();
                }
                Some((slot, _)) => delivered.push(slot),
            },
        )
        .unwrap();
        let scan_us = meter.elapsed().as_micros();
        assert_eq!(delivered, [1, 2, 0]);
        assert_eq!(progress, 101_000 / 256 * 256);
        assert_eq!(rows.map(|r| r.visited), [101_000, 0, 0]);
        assert_eq!(
            rows.map(|r| r.size),
            [
                Size::Complete(expected),
                Size::Complete(0),
                Size::Complete(0)
            ]
        );
        let start = Instant::now();
        assert_eq!(
            session.read(|_, _| panic!("revisited tree")).unwrap(),
            (rows, true)
        );
        let cache_us = start.elapsed().as_micros();
        session.boundary().unwrap();
        drop(session);
        let snapshot = outline.finish(rows).unwrap();
        assert_eq!(snapshot.folders().len(), 1004);
        assert_eq!(snapshot.folders()[1].files(), 100_000);
        assert_eq!(snapshot.folders()[1].total(), expected);
        assert_eq!(snapshot.folders()[1].children().len(), 10);
        assert!(snapshot.folders()[4..].iter().all(|node| node.direct() > 0));
        meter.observe();
        drop(snapshot);
        meter.finish(pass, 1);
        println!(
            "LAB_LARGE {pass} files=100000 dirs=1000 bytes={expected} scan_us={scan_us} cache_us={cache_us} resets={resets}"
        );
    }
    let stop = AtomicBool::new(false);
    let mut meter = resources::Meter::start();
    let mut requested = None;
    let mut delivered = Vec::new();
    let mut outline = Builder::lab();
    let result = cold_with(
        &root,
        target,
        &stop,
        Schedule::default(),
        Some(&mut outline),
        &mut |count| {
            meter.observe();
            if count == 50_176 {
                requested = Some(Instant::now());
                stop.store(true, Ordering::Release);
            }
        },
        |event| match event {
            Some((slot, _)) => delivered.push(slot),
            None => delivered.clear(),
        },
    );
    let cancel_us = requested.expect("cancellation point").elapsed().as_micros();
    assert!(matches!(result, Err("scan cancelled")));
    drop(result);
    drop(outline);
    assert_eq!(delivered, [1, 2]);
    meter.finish("large_cancel", 1);
    println!("LAB_LARGE cancel entries=50176 cancel_us={cancel_us} large_row=false");
    // SAFETY: restore this isolated worker before cleanup and the next test.
    unsafe {
        SetThreadPriority(
            GetCurrentThread(),
            windows::Win32::System::Threading::THREAD_MODE_BACKGROUND_END,
        )
        .unwrap()
    };
    drop(root);
    drop(files);
    drop(f);
    assert!(
        !base
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .try_exists()
            .unwrap()
    );
    println!("LAB_LARGE cleanup=ok");
}

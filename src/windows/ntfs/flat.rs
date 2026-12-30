//! Test-only wide directory. Compare every allocation with an independent
//! handle after closing the writer. Retain neither bodies nor a path list.
use super::{tests::Fixture, *};
use std::{fs, io::Write, path::PathBuf};
use windows::Win32::System::Threading::THREAD_MODE_BACKGROUND_END;

const COUNT: u32 = 100_000;

struct Files {
    dir: PathBuf,
    created: u32,
}
impl Files {
    fn path(&self, n: u32) -> PathBuf {
        self.dir.join(format!("item-{n:06}.bin"))
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        for n in 0..self.created {
            let _ = fs::remove_file(self.path(n));
        }
    }
}

pub(super) fn run(hosted: bool) {
    let mut f = Fixture::create("flat");
    let small = f.write(f.branch(1).join("small.bin"), 8192);
    let mut files = Files {
        dir: f.branch(0),
        created: 0,
    };
    let mut expected = 0;
    let data = [23; 4097];
    for n in 0..COUNT {
        let path = files.path(n);
        let mut file = fs::File::create_new(&path).unwrap();
        files.created += 1;
        let len = if n % 8 == 0 { 4097 } else { 2048 };
        file.write_all(&data[..len]).unwrap();
        drop(file);
        expected += Fixture::allocation(&path);
    }
    assert!(expected > 0);
    let root = f.handle();
    let target = hosted.then(|| device().expect("runner drive"));
    // SAFETY: change the isolated test thread only for the two scans.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN).unwrap() };
    for pass in ["flat_first", "flat_changed"] {
        let meter = resources::Meter::start();
        let mut outline = Builder::lab();
        let mut small_us = None;
        let mut resets = 0;
        let (mut session, rows) = cold(&root, target, Some(&mut outline), |event| match event {
            Some((1, row)) => {
                assert_eq!(row.size, Size::Complete(small));
                small_us = Some(meter.elapsed().as_micros());
            }
            Some((0, _)) => assert!(small_us.is_some()),
            None => {
                small_us = None;
                resets += 1;
            }
            _ => {}
        })
        .unwrap();
        let scan_us = meter.elapsed().as_micros();
        let small_us = small_us.unwrap();
        assert_eq!(rows.map(|r| r.visited), [COUNT, 1, 0]);
        assert_eq!(
            rows.map(|r| r.size),
            [
                Size::Complete(expected),
                Size::Complete(small),
                Size::Complete(0)
            ]
        );
        let start = Instant::now();
        assert_eq!(
            session.read(|_, _| panic!("revisited tree")).unwrap(),
            (rows, true)
        );
        let cache_us = start.elapsed().as_micros();
        let snapshot = outline.finish(rows).unwrap();
        assert_eq!(snapshot.folders().len(), 4);
        for (folder, count) in snapshot.folders().iter().zip([COUNT + 1, COUNT, 1, 0]) {
            assert_eq!(folder.files(), count);
        }
        assert_eq!(snapshot.folders()[1].direct(), expected);
        drop(snapshot);
        println!(
            "LAB_FLAT {pass} files={COUNT} bytes={expected} small_us={small_us} scan_us={scan_us} cache_us={cache_us} resets={resets}"
        );
        if pass == "flat_first" {
            let path = files.path(COUNT - 1);
            let before = Fixture::allocation(&path);
            let mut writer = fs::OpenOptions::new().append(true).open(&path).unwrap();
            writer.write_all(&data).unwrap();
            drop(writer);
            assert_eq!(session.watch.wait(2000), Err(super::super::watch::CHANGED));
            assert_eq!(
                session.read(|_, _| panic!("stale result")),
                Err(super::super::watch::CHANGED)
            );
            assert_eq!(
                session.read(|_, _| panic!("revoked session")),
                Err("session revoked")
            );
            let after = Fixture::allocation(&path);
            assert!(after > before);
            expected = expected - before + after;
            println!("LAB_FLAT stale=false revoked=true");
        }
        drop(session);
        meter.finish(pass, 1);
    }
    // SAFETY: restore the test thread before cleanup.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END).unwrap() };
    let temp = files.dir.parent().unwrap().parent().unwrap().to_owned();
    drop(root);
    drop(files);
    drop(f);
    assert!(!temp.try_exists().unwrap());
    println!("LAB_FLAT cleanup=ok");
}

//! CPU microbenchmark. Excludes filesystem, window discovery, IPC and drawing.
use folder_meter::{Language, Level, Size, format_bytes};
use std::{hint::black_box, time::Instant};
fn main() {
    for count in [20, 1_000, 100_000] {
        let mut level = Level::try_new(1, count, 16 << 20).expect("row budget");
        for i in 0..count {
            assert!(level.accept(
                level.ticket(i).unwrap(),
                Size::Complete((i as u128 + 1) * 4096)
            ));
        }
        let mut samples = Vec::with_capacity(1000);
        for k in 0..1050 {
            let start = Instant::now();
            let t = level.invalidate(k % count).unwrap();
            assert!(level.accept(t, Size::Complete(black_box(123456 + k as u128))));
            for row in 0..20 {
                let Some(Size::Complete(n)) = level.size(row) else {
                    unreachable!()
                };
                black_box(format_bytes(n, Language::Ru));
                black_box(level.bar(row, 112).unwrap());
            }
            if k >= 50 {
                samples.push(start.elapsed());
            }
        }
        samples.sort_unstable();
        println!(
            "rows={count} visible=20 p50={:?} p95={:?}",
            samples[499], samples[949]
        );
    }
}

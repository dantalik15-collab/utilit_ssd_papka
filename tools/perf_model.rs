//! Детерминированная модель очереди для SPEC.ru.md, раздел 7.4.
//! Один исполнитель, все папки видимы с начала, одно задание на папку.
//! Единица работы — одна запись. Диск, таймеры, ОС и стоимость переключений
//! не моделируются. Метрики показывают порядок готовности, а не время.
#![forbid(unsafe_code)]
use std::collections::VecDeque;

#[derive(Clone, Copy)]
enum Policy {
    Serial,
    Fixed(usize),
    TwoStage,
}

#[derive(Debug)]
struct ResultSet {
    ready: Vec<usize>,
    switches: usize,
}

fn simulate(sizes: &[usize], policy: Policy) -> ResultSet {
    let mut pending = VecDeque::from_iter(0..sizes.len());
    let mut left = sizes.to_vec();
    let mut ready = vec![0; sizes.len()];
    let mut work: usize = 0;
    let mut previous = None;
    let mut switches = 0;
    while let Some(i) = pending.pop_front() {
        let limit = match policy {
            Policy::Serial => usize::MAX,
            Policy::Fixed(n) => {
                assert!(n > 0);
                n
            }
            Policy::TwoStage if left[i] == sizes[i] => 128,
            Policy::TwoStage => 1024,
        };
        if left[i] != 0 && previous != Some(i) {
            switches += usize::from(previous.is_some());
            previous = Some(i);
        }
        let count = left[i].min(limit);
        work = work.checked_add(count).expect("Переполнение счётчика");
        left[i] -= count;
        if left[i] == 0 {
            ready[i] = work;
        } else {
            pending.push_back(i);
        }
    }
    ResultSet { ready, switches }
}

fn main() {
    println!("case,policy,first,p95,last,switches");
    let mut mixed = vec![16; 20];
    mixed[0] = 100_000;
    let mut reversed = mixed.clone();
    reversed.reverse();
    for (name, sizes) in [
        ("large_first", mixed),
        ("large_last", reversed),
        ("equal", vec![1000; 20]),
        ("all_small", vec![16; 20]),
    ] {
        for (strategy, policy) in [
            ("serial", Policy::Serial),
            ("fixed128", Policy::Fixed(128)),
            ("two_stage", Policy::TwoStage),
        ] {
            let ResultSet {
                mut ready,
                switches,
            } = simulate(&sizes, policy);
            ready.sort_unstable();
            let p95 = (ready.len() * 95).div_ceil(100) - 1;
            println!(
                "{name},{strategy},{},{},{},{switches}",
                ready[0],
                ready[p95],
                ready.last().unwrap()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn large_first_does_not_block_small_tasks() {
        let mut sizes = [16; 20];
        sizes[0] = 100_000;
        let r = simulate(&sizes, Policy::TwoStage);
        assert_eq!((r.ready[1], r.ready[19], r.ready[0]), (144, 432, 100_304));
    }
    #[test]
    fn uniform_inputs_show_cost_of_fairness() {
        let sizes = [1000; 20];
        let serial = simulate(&sizes, Policy::Serial);
        let fixed = simulate(&sizes, Policy::Fixed(128));
        let adaptive = simulate(&sizes, Policy::TwoStage);
        assert_eq!(
            (serial.ready[0], adaptive.ready[0], fixed.ready[0]),
            (1000, 3432, 18024)
        );
        assert!(adaptive.switches < fixed.switches);
    }
    #[test]
    fn short_jobs_stay_in_order() {
        let sizes = [16; 20];
        assert_eq!(
            simulate(&sizes, Policy::TwoStage).ready,
            simulate(&sizes, Policy::Serial).ready
        );
    }
    #[test]
    fn empty_queue_and_boundaries() {
        assert!(simulate(&[], Policy::TwoStage).ready.is_empty());
        assert_eq!(
            simulate(&[0, 128, 129], Policy::TwoStage).ready,
            [0, 128, 257]
        );
        assert_eq!(simulate(&[100_000], Policy::TwoStage).switches, 0);
    }
    #[test]
    fn large_last_keeps_fast_first_result() {
        let mut sizes = [16; 20];
        sizes[19] = 100_000;
        let r = simulate(&sizes, Policy::TwoStage);
        assert_eq!((r.ready[0], r.ready[18], r.ready[19]), (16, 304, 100_304));
    }
    #[test]
    fn no_work_lost_or_duplicated() {
        for a in [0, 1, 16, 128, 129, 1152, 1153, 10_000] {
            for b in 0..=256 {
                let sizes = [a, b, 257 - b];
                for policy in [Policy::Serial, Policy::Fixed(128), Policy::TwoStage] {
                    let result = simulate(&sizes, policy);
                    assert_eq!(result.ready.iter().max(), Some(&(a + 257)));
                    for (n, done) in sizes.iter().zip(result.ready) {
                        assert!(*n <= done);
                    }
                }
            }
        }
    }
}

// SPDX-License-Identifier: Apache-2.0

//! Offer more events than fit in one queue, including a deterministic stall.

use sprintr_otap::{Logger, recording::benchmark::pressure_sink};
use sprintr_prototype::{info, otap::profile, set_stack_limit};
use std::{env, num::NonZeroUsize, process::Command, sync::Barrier, thread, time::Instant};

const EVENTS: usize = 65_536;
const ROW_LIMIT: usize = 4096;

fn sample(mode: &str, workers: usize) {
    set_stack_limit(0).unwrap();
    profile::enable();
    let limit = NonZeroUsize::new(match mode {
        "running" | "stalled-rows" => 8 << 20,
        "stalled-bytes" => 64 << 10,
        _ => panic!("unknown mode: {mode}"),
    })
    .unwrap();
    let (sink, report) = pressure_sink(limit, mode != "running").unwrap();
    let recorder = Logger::new(sink, limit).start_threaded().unwrap();

    let ready = Barrier::new(workers + 1);
    let go = Barrier::new(workers + 1);
    let payload = "x".repeat(128);
    let payload = payload.as_str();
    let produce = |worker: usize| {
        ready.wait();
        go.wait();
        for i in (worker..EVENTS).step_by(workers) {
            let n = i as u64;
            info!("event {n:x} {payload:s}");
        }
    };
    let elapsed = thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|i| scope.spawn(move || produce(i)))
            .collect();
        ready.wait();
        let start = Instant::now();
        go.wait();
        for handle in handles {
            handle.join().unwrap();
        }
        start.elapsed()
    });
    let start = Instant::now();
    recorder.finish().unwrap();
    let finish = start.elapsed();
    // The consumer also receives one startup announcement.
    let report = report.recv().unwrap();
    assert_eq!(report.drained, EVENTS + 1);
    assert!(report.stalled_bytes <= limit.get());
    match mode {
        "stalled-rows" => {
            assert_eq!(report.stalled_rows, ROW_LIMIT);
            assert!(report.stalled_bytes < limit.get());
        }
        "stalled-bytes" => {
            assert!(report.stalled_rows < ROW_LIMIT);
            assert!(limit.get() - report.stalled_bytes < report.waiting_bytes);
        }
        _ => {}
    }
    println!(
        "{workers},{mode},{EVENTS},{},{},{},{},{}",
        report.drained,
        report.stalled_rows,
        report.stalled_bytes,
        elapsed.as_nanos(),
        finish.as_nanos()
    );
}

fn main() {
    let mut args = env::args().skip(1);
    if args.next().as_deref() == Some("--sample") {
        return sample(&args.next().unwrap(), args.next().unwrap().parse().unwrap());
    }
    let exe = env::current_exe().unwrap();
    println!(
        "workers,consumer,offered,drained_with_startup,stalled_rows,stalled_bytes,producer_ns,finish_ns"
    );
    for workers in [1, 4] {
        for mode in ["running", "stalled-rows", "stalled-bytes"] {
            let output = Command::new(&exe)
                .args(["--sample", mode, &workers.to_string()])
                .output()
                .unwrap();
            let stats = String::from_utf8(output.stderr).unwrap();
            assert!(output.status.success(), "{workers} {mode}: {stats}");
            assert!(
                stats.starts_with(&format!(
                    "sprintr_queue attempts={} rejected=0 ",
                    EVENTS + 1
                )),
                "{stats}"
            );
            print!("{}{}", String::from_utf8(output.stdout).unwrap(), stats);
        }
    }
}

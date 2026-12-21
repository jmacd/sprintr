// SPDX-License-Identifier: Apache-2.0

//! Offer more events than fit in one queue, including a deterministic stall.

use sprintr_otap::{Logger, recording::benchmark::pressure_sink};
use sprintr_prototype::{otap::profile, set_stack_limit};
use std::{env, io, num::NonZeroUsize, process::Command, sync::Barrier, thread, time::Instant};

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
    let (release, gate) = flume::bounded(1);
    let (sink, drained) = pressure_sink(limit, gate).unwrap();
    let recorder = Logger::new(sink, limit).start_threaded().unwrap();
    if mode == "running" {
        release.send(()).unwrap();
    }

    let ready = Barrier::new(workers + 1);
    let go = Barrier::new(workers + 1);
    let payload = "x".repeat(128);
    let payload = payload.as_str();
    let produce = |worker: usize| {
        let mut accepted = 0;
        ready.wait();
        go.wait();
        for i in (worker..EVENTS).step_by(workers) {
            let n = i as u64;
            // Count expected rejections directly instead of printing each one.
            match sprintr_prototype::__record!(sprintr_prototype; [sprintr_prototype::schema::log_level::INFO];
                "event {n:x} {payload:s}")
            {
                Ok(Some(_)) => accepted += 1,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                other => panic!("unexpected admission result: {other:?}"),
            }
        }
        accepted
    };
    let (accepted, elapsed) = thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|i| scope.spawn(move || produce(i)))
            .collect();
        ready.wait();
        let start = Instant::now();
        go.wait();
        let accepted: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
        (accepted, start.elapsed())
    });
    let start = Instant::now();
    if mode != "running" {
        release.send(()).unwrap();
    }
    let outcome = recorder.finish();
    let finish = start.elapsed();
    let rejected = EVENTS - accepted;
    if rejected == 0 {
        outcome.unwrap();
    } else {
        assert_eq!(outcome.unwrap_err().kind(), io::ErrorKind::WouldBlock);
    }
    // The consumer also receives one startup announcement.
    let (count, bytes) = drained.recv().unwrap();
    assert_eq!(count, accepted + 1);
    assert!(accepted > 0);
    match mode {
        "stalled-rows" => {
            assert_eq!(count, ROW_LIMIT);
            assert!(bytes < limit.get());
        }
        "stalled-bytes" => {
            assert!(count < ROW_LIMIT);
            assert!(bytes <= limit.get());
            assert!(limit.get() - bytes < 2 * payload.len());
        }
        _ => {}
    }
    println!(
        "{workers},{mode},{EVENTS},{accepted},{rejected},{count},{},{}",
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
        "workers,consumer,offered,accepted,rejected,drained_with_startup,producer_ns,finish_ns"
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
                stats.starts_with(&format!("sprintr_queue attempts={} ", EVENTS + 1)),
                "{stats}"
            );
            print!("{}{}", String::from_utf8(output.stdout).unwrap(), stats);
        }
    }
}

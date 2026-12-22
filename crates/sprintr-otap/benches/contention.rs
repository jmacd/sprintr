// SPDX-License-Identifier: Apache-2.0

//! Fixed work across producers. Each process can install only one recorder.

use sprintr_otap::{
    Logger,
    recording::benchmark::{copy_sink, queue_sink},
};
use sprintr_prototype::{context, otap::profile, set_stack_limit};
use std::{env, hint::black_box, num::NonZeroUsize, process::Command, thread, time::Instant};

// Even a paused consumer can admit the entire burst plus startup and warmup.
const EVENTS: usize = 4000;
const LIMIT: NonZeroUsize = NonZeroUsize::new(8 << 20).unwrap();
const MODES: [&str; 5] = [
    "off",
    "scoped-copy",
    "process-copy",
    "process-queue",
    "threaded-queue",
];

fn sample(mode: &str, workers: usize) {
    set_stack_limit(0).unwrap();
    let recorder = match mode {
        "off" | "scoped-copy" => None,
        "process-copy" => Some(Logger::new(copy_sink(), LIMIT).start_process().unwrap()),
        "process-queue" => Some(
            Logger::new(queue_sink(LIMIT).unwrap(), LIMIT)
                .start_process()
                .unwrap(),
        ),
        "threaded-queue" => Some(
            Logger::new(queue_sink(LIMIT).unwrap(), LIMIT)
                .start_threaded()
                .unwrap(),
        ),
        _ => panic!("unknown mode: {mode}"),
    };
    let elapsed = thread::scope(|scope| {
        let (ready, arrived) = flume::bounded(workers);
        let (start, go) = flume::bounded(workers);
        let mut handles = Vec::new();
        for worker in 0..workers {
            let ready = ready.clone();
            let go = go.clone();
            handles.push(scope.spawn(move || {
                let emit = |i: usize| {
                    let n = black_box(i as u64);
                    if mode != "off" {
                        assert!(context!("read {n:x} bytes").origin().is_some());
                    }
                };
                let run = || {
                    emit(0);
                    ready.send(()).unwrap();
                    drop(ready);
                    go.recv().unwrap();
                    for i in (worker..EVENTS).step_by(workers) {
                        emit(i);
                    }
                    Instant::now()
                };
                if mode == "scoped-copy" {
                    let mut logger = Logger::new(copy_sink(), LIMIT);
                    logger.start().unwrap();
                    let end = logger.with_default(run);
                    logger.flush().unwrap();
                    end
                } else {
                    run()
                }
            }));
        }
        drop(ready);
        for _ in 0..workers {
            arrived.recv().unwrap();
        }
        let begin = Instant::now();
        for _ in 0..workers {
            start.send(()).unwrap();
        }
        let end = handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .max()
            .unwrap();
        end - begin
    });
    if let Some(recorder) = recorder {
        recorder.finish().unwrap();
    }
    println!("{}", elapsed.as_nanos());
}

fn main() {
    let mut args = env::args().skip(1);
    if args.next().as_deref() == Some("--sample") {
        let mode = args.next().unwrap();
        let workers = args.next().unwrap().parse().unwrap();
        if args.next().as_deref() == Some("--profile") {
            profile::enable();
        }
        return sample(&mode, workers);
    }

    let exe = env::current_exe().unwrap();
    println!("workers,mode,events,round,producer_ns");
    for workers in [1, 2, 4] {
        for round in 0..3 * MODES.len() {
            for offset in 0..MODES.len() {
                let mode = MODES[(round + offset) % MODES.len()];
                let output = Command::new(&exe)
                    .args(["--sample", mode, &workers.to_string()])
                    .output()
                    .unwrap();
                assert!(
                    output.status.success() && output.stderr.is_empty(),
                    "{mode}: {}: {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                );
                let ns: u128 = std::str::from_utf8(&output.stdout)
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                println!("{workers},{mode},{EVENTS},{},{ns}", round + 1);
            }
        }
    }
    // Probe separately: clock reads and try_lock change the critical section.
    for workers in [1, 2, 4] {
        for mode in ["process-copy", "process-queue", "threaded-queue"] {
            let output = Command::new(&exe)
                .args(["--sample", mode, &workers.to_string(), "--profile"])
                .output()
                .unwrap();
            let stats = String::from_utf8(output.stderr).unwrap();
            println!("workers={workers} mode={mode}\n{stats}");
            assert!(output.status.success());
            if mode == "threaded-queue" {
                assert!(!stats.contains("sprintr_lock"));
            } else {
                assert!(stats.contains(&format!("sprintr_lock calls={} ", EVENTS + workers)));
            }
            if mode.ends_with("-queue") {
                assert!(stats.contains(&format!(
                    "sprintr_queue attempts={} rejected=0 ",
                    EVENTS + workers + 1
                )));
            }
        }
    }
}

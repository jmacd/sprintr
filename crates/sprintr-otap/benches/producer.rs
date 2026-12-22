// SPDX-License-Identifier: Apache-2.0

mod common;

use common::{CALLS, Case};
use std::time::{Duration, Instant};

fn elapsed(batch: &mut dyn FnMut()) -> Duration {
    let start = Instant::now();
    batch();
    start.elapsed()
}

fn report(depth: usize, case: Case, stage: &str, samples: &mut [Duration]) {
    samples.sort_unstable();
    let ns = |p: usize| samples[(samples.len() - 1) * p / 100].as_nanos() as f64 / CALLS as f64;
    println!(
        "{depth},{case:?},{stage},{CALLS},{},{:.2},{:.2},{:.2}",
        case.rows(),
        ns(50),
        ns(95),
        ns(99)
    );
}

fn main() {
    println!(
        "stack_limit,case,stage,calls,rows,p50_mean_ns_per_call,p95_mean_ns_per_call,p99_mean_ns_per_call"
    );
    common::run(101, elapsed, report);
}

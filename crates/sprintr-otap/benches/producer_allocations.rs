// SPDX-License-Identifier: Apache-2.0

mod common;

use allocation_counter::AllocationInfo;
use common::{CALLS, Case};

fn report(depth: usize, case: Case, stage: &str, samples: &mut [AllocationInfo]) {
    let counts = samples[0];
    println!(
        "{depth},{case:?},{stage},{CALLS},{},{},{}",
        case.rows(),
        counts.count_total,
        counts.bytes_total
    );
}

fn main() {
    println!("stack_limit,case,stage,calls,rows,allocations,allocated_bytes");
    common::run(1, |batch| allocation_counter::measure(batch), report);
}

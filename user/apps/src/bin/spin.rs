//! spin: CPU-bound worker for scheduling tests.
//!
//!   spin [ms]   busy-loop for `ms` milliseconds (default 1000), then print
//!               "spin <pid> start=<t0> end=<t1> loops=<n>" and exit 0.

#![no_std]
#![no_main]

use libquartz::prelude::*;

libquartz::entry!(main);

fn main(args: Args) -> i32 {
    let ms: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(1000);
    let t0 = process::clock_ms();
    let mut loops = 0u64;
    while process::clock_ms() - t0 < ms {
        for _ in 0..1000 {
            loops = core::hint::black_box(loops + 1);
        }
    }
    let t1 = process::clock_ms();
    println!("spin {} start={} end={} loops={}", process::getpid(), t0, t1, loops);
    0
}

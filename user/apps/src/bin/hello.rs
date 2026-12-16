//! hello: the smallest real QuartzOS program. Prints who it is and its
//! arguments, then exits with code 0 (or the number given as `--exit N`).

#![no_std]
#![no_main]

use libquartz::prelude::*;

libquartz::entry!(main);

fn main(args: Args) -> i32 {
    println!("hello from \x1b[1muser space\x1b[0m: pid {}, {} argument(s)", process::getpid(), args.len());
    for (i, a) in args.iter().enumerate() {
        println!("  argv[{i}] = {a}");
    }
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--exit" {
            return it.next().and_then(|n| n.parse().ok()).unwrap_or(0);
        }
    }
    0
}

//! ping: client for `echod`. Connects to a named port, sends N messages,
//! checks every reply, and reports the round-trip time.
//!
//!   ping [count] [name] [--quit]

#![no_std]
#![no_main]

use libquartz::prelude::*;

libquartz::entry!(main);

fn main(args: Args) -> i32 {
    let count: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(10);
    let name = args.iter().skip(2).find(|a| !a.starts_with("--")).unwrap_or("echo");
    let quit = args.iter().any(|a| a == "--quit");

    let ch = match libquartz::ipc::connect(name) {
        Ok(c) => c,
        Err(e) => {
            println!("ping: cannot connect to '{name}': {} (is echod running? try: echod &)", e.name());
            return 1;
        }
    };
    let mut buf = [0u8; 64];
    let t0 = process::clock_ms();
    for i in 0..count {
        let msg = format!("ping {i}");
        if let Err(e) = ch.send_all(msg.as_bytes()) {
            println!("ping: send failed: {}", e.name());
            return 1;
        }
        match ch.recv(&mut buf) {
            Ok(r) if &buf[..r.len] == msg.as_bytes() => {}
            Ok(_) => {
                println!("ping: reply {i} did not match");
                return 1;
            }
            Err(e) => {
                println!("ping: recv failed: {}", e.name());
                return 1;
            }
        }
    }
    let dt = process::clock_ms() - t0;
    println!("ping: {count} round trips to '{name}' in {dt} ms ({} us each)", if count > 0 { dt * 1000 / count } else { 0 });
    if quit {
        let _ = ch.send(b"quit");
        let _ = ch.recv(&mut buf);
    }
    0
}
